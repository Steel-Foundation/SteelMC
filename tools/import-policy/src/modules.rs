use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fs, io};

use serde_json::Value;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Attribute, Block, Expr, ItemMod, Lit, Meta, Token};

pub(crate) type ModulePath = Vec<Option<String>>;
type Contexts = BTreeSet<ModulePath>;

pub(crate) struct Modules(BTreeMap<PathBuf, Contexts>);

impl Modules {
    pub(crate) fn load(
        workspace: &Path,
        sources: BTreeSet<PathBuf>,
    ) -> Result<Self, Box<dyn Error>> {
        let mut manifests = vec![workspace.join("Cargo.toml")];
        for directory in fs::read_dir(workspace.join("tools"))? {
            let manifest = directory?.path().join("Cargo.toml");
            if manifest.is_file() {
                manifests.push(manifest);
            }
        }

        let mut modules = Self(BTreeMap::new());
        let mut walked = BTreeSet::new();
        for manifest in manifests {
            for root in crate_roots(&manifest)? {
                let directory = root
                    .parent()
                    .ok_or_else(|| io::Error::other("crate root has no directory"))?;
                modules.walk(
                    root.clone(),
                    directory.to_path_buf(),
                    Vec::new(),
                    &sources,
                    &mut walked,
                    &mut Vec::new(),
                )?;
            }
        }
        Ok(modules)
    }

    pub(crate) fn contexts(&self, path: &Path) -> Option<&Contexts> {
        self.0.get(path)
    }

    fn walk(
        &mut self,
        source: PathBuf,
        directory: PathBuf,
        module: ModulePath,
        sources: &BTreeSet<PathBuf>,
        walked: &mut BTreeSet<(PathBuf, PathBuf, ModulePath)>,
        ancestors: &mut Vec<PathBuf>,
    ) -> Result<(), Box<dyn Error>> {
        if !sources.contains(&source)
            || !walked.insert((source.clone(), directory.clone(), module.clone()))
        {
            return Ok(());
        }
        if ancestors.contains(&source) {
            return Err(io::Error::other(format!(
                "cyclic module declaration for {}",
                source.display()
            ))
            .into());
        }

        let text = fs::read_to_string(&source)?;
        let file = syn::parse_file(&text)
            .map_err(|error| io::Error::other(format!("{}: {error}", source.display())))?;
        let attribute_dir = source
            .parent()
            .ok_or_else(|| io::Error::other("module source has no directory"))?;
        let mut children = Children {
            module: module.clone(),
            directory,
            attribute_dir: attribute_dir.to_path_buf(),
            in_block: false,
            children: Vec::new(),
        };
        children.visit_file(&file);
        self.0.entry(source.clone()).or_default().insert(module);

        ancestors.push(source);
        for (child, directory, module) in children.children {
            // A declaration can refer to an unavailable platform-specific or generated module.
            if !child.is_file() {
                continue;
            }
            let child = child.canonicalize()?;
            self.walk(child, directory, module, sources, walked, ancestors)?;
        }
        ancestors.pop();
        Ok(())
    }
}

fn crate_roots(manifest: &Path) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let output = Command::new("cargo")
        .args([
            "metadata",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(manifest)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "cargo metadata for {}: {}",
            manifest.display(),
            String::from_utf8_lossy(&output.stderr).trim_end()
        ))
        .into());
    }
    let metadata: Value = serde_json::from_slice(&output.stdout)?;
    let packages = metadata["packages"]
        .as_array()
        .ok_or_else(|| io::Error::other("cargo metadata did not contain packages"))?;
    let mut roots = Vec::new();
    for package in packages {
        let targets = package["targets"]
            .as_array()
            .ok_or_else(|| io::Error::other("cargo metadata did not contain package targets"))?;
        for target in targets {
            let path = target["src_path"].as_str().ok_or_else(|| {
                io::Error::other("cargo metadata did not contain a target source path")
            })?;
            roots.push(Path::new(path).canonicalize()?);
        }
    }
    Ok(roots)
}

struct Children {
    module: ModulePath,
    directory: PathBuf,
    attribute_dir: PathBuf,
    in_block: bool,
    children: Vec<(PathBuf, PathBuf, ModulePath)>,
}

impl<'ast> Visit<'ast> for Children {
    fn visit_block(&mut self, block: &'ast Block) {
        let previous = std::mem::replace(&mut self.in_block, true);
        visit::visit_block(self, block);
        self.in_block = previous;
    }

    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        let name = item.ident.to_string();
        let dirname = name.strip_prefix("r#").unwrap_or(&name);
        let default_directory = self.directory.join(dirname);
        let (default, paths) = path_attributes(&item.attrs);
        self.module.push((!self.in_block).then(|| name.clone()));
        if item.content.is_some() {
            let directories = paths
                .iter()
                .map(|path| self.attribute_dir.join(path.value()))
                .chain(default.then_some(default_directory))
                .collect::<Vec<_>>();
            for directory in directories {
                let old_directory = std::mem::replace(&mut self.directory, directory.clone());
                let old_attribute_dir = std::mem::replace(&mut self.attribute_dir, directory);
                let old_block = std::mem::replace(&mut self.in_block, false);
                visit::visit_item_mod(self, item);
                self.directory = old_directory;
                self.attribute_dir = old_attribute_dir;
                self.in_block = old_block;
            }
        } else {
            if default {
                for path in [
                    self.directory.join(format!("{dirname}.rs")),
                    default_directory.join("mod.rs"),
                ] {
                    self.children
                        .push((path, default_directory.clone(), self.module.clone()));
                }
            }
            for value in paths {
                let path = self.attribute_dir.join(value.value());
                if let Some(parent) = path.parent() {
                    self.children
                        .push((path.clone(), parent.to_path_buf(), self.module.clone()));
                }
            }
        }
        self.module.pop();
    }
}

fn path_attributes(attributes: &[Attribute]) -> (bool, Vec<syn::LitStr>) {
    let mut default = true;
    let mut paths = Vec::new();
    for attr in attributes {
        if let Meta::NameValue(value) = &attr.meta
            && value.path.is_ident("path")
            && let Expr::Lit(expr) = &value.value
            && let Lit::Str(value) = &expr.lit
        {
            paths.push(value.clone());
            default = false;
        }
        if let Meta::List(list) = &attr.meta {
            cfg_paths(list, &mut paths);
        }
    }
    (default, paths)
}

fn cfg_paths(list: &syn::MetaList, paths: &mut Vec<syn::LitStr>) {
    if !list.path.is_ident("cfg_attr") {
        return;
    }
    if let Ok(args) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated) {
        for meta in args.into_iter().skip(1) {
            match meta {
                Meta::NameValue(value) if value.path.is_ident("path") => {
                    if let Expr::Lit(expr) = value.value
                        && let Lit::Str(value) = expr.lit
                    {
                        paths.push(value);
                    }
                }
                Meta::List(list) => cfg_paths(&list, paths),
                _ => {}
            }
        }
    }
}

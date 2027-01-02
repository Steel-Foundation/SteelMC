use std::collections::BTreeSet;

use syn::spanned::Spanned;
use syn::{Item, ItemUse, UseTree};

use crate::fix::rustfmt;
use crate::modules::ModulePath;
use crate::policy::{
    Group, import_groups, overindented_lines, repeated_super, repeated_super_after,
};

type Contexts<'a> = (Option<&'a BTreeSet<ModulePath>>, &'a ModulePath);
type Rewritten = Vec<(Option<Group>, String)>;

pub(crate) fn rewrite_import(
    import: &ItemUse,
    source: &str,
    start: usize,
    needs_split: bool,
    locals: &BTreeSet<String>,
    module_contexts: Option<&BTreeSet<ModulePath>>,
    inline_modules: &ModulePath,
) -> Result<Rewritten, String> {
    let contexts = (module_contexts, inline_modules);
    let tree = &import.tree;
    let groups = import_groups(tree, locals);
    let repeated = repeated_super(tree).is_some();
    if repeated
        && !needs_split
        && let Some(rewritten) = rewrite_prefix(tree, source, start, contexts)?
    {
        return Ok(vec![(Some(Group::Local), rewritten)]);
    }
    if !repeated && groups.len() == 1 {
        let formatted = rustfmt(source, Some("imports_granularity=Module"))?;
        let file = syn::parse_file(&formatted).map_err(|error| error.to_string())?;
        let lines: Vec<_> = formatted.lines().collect();
        if file.items.iter().all(|item| matches!(item, Item::Use(import) if overindented_lines(import, &lines).next().is_none())) {
            return Ok(vec![(groups.first().copied(), formatted.trim_end().to_owned())]);
        }
    }

    if source.contains("//") || source.contains("/*") {
        return Err("cannot split this import automatically without moving comments".into());
    }
    if import.attrs.iter().any(|attr| !attr.path().is_ident("cfg")) {
        return Err(
            "cannot split this import automatically without changing the scope of its attributes"
                .into(),
        );
    }
    let header = &source[..tree.span().byte_range().start - start];
    let mut rewritten = Vec::new();
    split(
        tree,
        header,
        locals,
        contexts,
        &mut Vec::new(),
        &mut rewritten,
    )?;
    Ok(rewritten)
}

fn rewrite_prefix(
    tree: &UseTree,
    source: &str,
    start: usize,
    contexts: Contexts<'_>,
) -> Result<Option<String>, String> {
    let mut remainder = tree;
    let mut prefix = None;
    let mut levels = 0;
    while let UseTree::Path(path) = remainder {
        if levels == 0 && path.ident == "self" && prefix.is_none() {
            prefix = Some((
                path.ident.span().byte_range().start,
                path.colon2_token.span().byte_range().end,
            ));
        } else if path.ident == "super" {
            let first =
                prefix.map_or_else(|| path.ident.span().byte_range().start, |(first, _)| first);
            prefix = Some((first, path.colon2_token.span().byte_range().end));
            levels += 1;
        } else {
            break;
        }
        remainder = &path.tree;
    }
    let Some((first, end)) = prefix else {
        return Ok(None);
    };
    let old = &source[first - start..end - start];
    if levels < 2 || repeated_super_after(remainder, true).is_some() || old.contains('/') {
        return Ok(None);
    }
    let absolute = absolute_prefix(contexts, levels)?.join("::");
    let mut rewritten = source.to_owned();
    rewritten.replace_range(first - start..end - start, &format!("{absolute}::"));
    Ok(Some(rewritten))
}

fn split(
    tree: &UseTree,
    header: &str,
    locals: &BTreeSet<String>,
    contexts: Contexts<'_>,
    prefix: &mut Vec<String>,
    output: &mut Rewritten,
) -> Result<(), String> {
    let (terminal, alias) = match tree {
        UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            let result = split(&path.tree, header, locals, contexts, prefix, output);
            prefix.pop();
            return result;
        }
        UseTree::Group(group) if !group.items.is_empty() => {
            for item in &group.items {
                split(item, header, locals, contexts, prefix, output)?;
            }
            return Ok(());
        }
        UseTree::Group(_) => ("{}".into(), None),
        UseTree::Glob(_) => ("*".into(), None),
        UseTree::Name(name) => (name.ident.to_string(), None),
        UseTree::Rename(rename) => (rename.ident.to_string(), Some(rename.rename.to_string())),
    };

    let mut path = prefix.clone();
    path.push(terminal);
    let group = path
        .first()
        .filter(|root| *root != "{}" && *root != "*")
        .map(|root| Group::for_root(root, locals));
    let begins_with_self = usize::from(path.first().is_some_and(|first| first == "self"));
    let levels = path[begins_with_self..]
        .iter()
        .take_while(|part| *part == "super")
        .count();
    if levels > 1 {
        path.splice(
            ..begins_with_self + levels,
            absolute_prefix(contexts, levels)?,
        );
    }
    let alias = alias.map_or_else(String::new, |alias| format!(" as {alias}"));
    let path = if path.len() > 1 && path.last().is_some_and(|last| last == "self") {
        // A grouped `self` import brings in only the type namespace.
        path.pop();
        format!("{}::{{self{alias}}}", path.join("::"))
    } else {
        format!("{}{alias}", path.join("::"))
    };
    output.push((group, format!("{header}{path};")));
    Ok(())
}

fn absolute_prefix(
    (contexts, inline_modules): Contexts<'_>,
    levels: usize,
) -> Result<Vec<String>, String> {
    let contexts = contexts.ok_or(
        "cannot resolve repeated `super` without a Cargo module declaration for this file",
    )?;
    let mut result = None;
    for module in contexts {
        let Some(depth) = (module.len() + inline_modules.len()).checked_sub(levels) else {
            return Err("the import traverses above its crate root".into());
        };
        let mut path = vec!["crate".to_owned()];
        for component in module.iter().chain(inline_modules).take(depth) {
            let component = component
                .as_ref()
                .ok_or("the target is inside a block-local module with no `crate::` path")?;
            path.push(component.to_owned());
        }
        if result.as_ref().is_some_and(|previous| *previous != path) {
            return Err("this file belongs to multiple modules with different `crate::` paths for the import".into());
        }
        result = Some(path);
    }
    result.ok_or_else(|| "cannot resolve the containing Cargo module".into())
}

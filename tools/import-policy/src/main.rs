use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::{fs, io};

use tempfile::NamedTempFile;

use crate::fix::fix;
use crate::modules::Modules;
use crate::policy::{REPEATED_SUPER, check};

mod fix;
mod modules;
mod policy;
mod rewrite_import;

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("import-policy: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<bool, Box<dyn Error>> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("cannot locate the Steel workspace"))?;
    let mut args = std::env::args_os().skip(1).peekable();
    let write = args.peek().is_some_and(|arg| arg == "--fix");
    if write {
        args.next();
    }
    let args: Vec<OsString> = args.collect();
    let paths = if args.is_empty() {
        git_sources(workspace, false)?
    } else {
        args.into_iter().map(PathBuf::from).collect()
    };

    let mut passed = true;
    let mut modules = None;
    for path in paths {
        let source = match fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) => {
                eprintln!("{}: {error}", path.display());
                passed = false;
                continue;
            }
        };
        let mut errors = check(&source);
        if write && !errors.is_empty() {
            let target = path.canonicalize()?;
            if modules.is_none() && errors.iter().any(|(_, message)| message == REPEATED_SUPER) {
                let mut sources = BTreeSet::new();
                for source in git_sources(workspace, true)? {
                    match source.canonicalize() {
                        Ok(source) => {
                            sources.insert(source);
                        }
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                modules = Some(Modules::load(workspace, sources)?);
            }
            let contexts = modules
                .as_ref()
                .and_then(|modules| modules.contexts(&target));
            match fix(&source, contexts) {
                Ok(fixed) => {
                    errors = check(&fixed);
                    if errors.is_empty() {
                        write_source(&target, &source, &fixed)?;
                        eprintln!("{}: fixed imports", path.display());
                    } else {
                        eprintln!(
                            "{}: automatic fix still violates the import policy; file unchanged",
                            path.display()
                        );
                    }
                }
                Err(error) => errors.push(error),
            }
        }
        for (line, message) in errors {
            eprintln!("{}:{line}: {message}", path.display());
            passed = false;
        }
    }
    Ok(passed)
}

fn git_sources(workspace: &Path, include_untracked: bool) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let mut git = Command::new("git");
    git.current_dir(workspace).args(["ls-files", "-z"]);
    if include_untracked {
        git.args(["--cached", "--others", "--exclude-standard"]);
    }
    let output = git.args(["--", "*.rs"]).output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        ))
        .into());
    }
    Ok(String::from_utf8(output.stdout)?
        .split_terminator('\0')
        .map(|path| workspace.join(path))
        .filter(|path| path.is_file())
        .collect())
}

fn write_source(path: &Path, source: &str, fixed: &str) -> Result<(), Box<dyn Error>> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("source file has no parent directory"))?;
    let mut temporary = NamedTempFile::new_in(parent)?;
    temporary
        .as_file()
        .set_permissions(path.metadata()?.permissions())?;
    temporary.write_all(fixed.as_bytes())?;
    if fs::read_to_string(path)? != source {
        return Err(
            io::Error::other(format!("{} changed during the import fix", path.display())).into(),
        );
    }
    temporary.persist(path)?;
    Ok(())
}

use std::collections::BTreeSet;
use std::io::Write;
use std::ops::Range;
use std::process::{Command, Stdio};

use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Block, File, Item, ItemMod, ItemUse, Stmt};

use crate::modules::ModulePath;
use crate::policy::{
    INDENT_WIDTH, has_blank_line, import_groups, indentation, local_modules, overindented_lines,
    repeated_super,
};
use crate::rewrite_import::rewrite_import;

pub(crate) fn fix(
    source: &str,
    contexts: Option<&BTreeSet<ModulePath>>,
) -> Result<String, (usize, String)> {
    let file =
        syn::parse_file(source).map_err(|error| (error.span().start().line, error.to_string()))?;
    let syntax_source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let syntax_source = file
        .shebang
        .as_deref()
        .and_then(|line| syntax_source.strip_prefix(line))
        .unwrap_or(syntax_source);
    let mut fixer = Fixer {
        source: syntax_source,
        lines: syntax_source.lines().collect(),
        contexts,
        inline_modules: Vec::new(),
        in_block: false,
        edits: Vec::new(),
        error: None,
    };
    fixer.visit_file(&file);
    if let Some(error) = fixer.error {
        return Err(error);
    }
    let prefix = source.len() - syntax_source.len();
    let mut result = source.to_string();
    fixer.edits.sort_by_key(|(range, _)| range.start);
    for (range, replacement) in fixer.edits.into_iter().rev() {
        result.replace_range(prefix + range.start..prefix + range.end, &replacement);
    }
    Ok(result)
}

struct Fixer<'src> {
    source: &'src str,
    lines: Vec<&'src str>,
    contexts: Option<&'src BTreeSet<ModulePath>>,
    inline_modules: ModulePath,
    in_block: bool,
    edits: Vec<(Range<usize>, String)>,
    error: Option<(usize, String)>,
}

impl Fixer<'_> {
    fn inspect<'ast>(&mut self, items: impl Iterator<Item = Option<&'ast Item>> + Clone) {
        let locals = local_modules(items.clone());
        let mut run = Vec::new();
        for item in items.chain(std::iter::once(None)) {
            if let Some(Item::Use(import)) = item {
                run.push(import);
            } else if !run.is_empty() {
                if self.error.is_none()
                    && let Err(error) = self.fix_run(&run, &locals)
                {
                    self.error = Some(error);
                    return;
                }
                run.clear();
            }
        }
    }

    fn fix_run(
        &mut self,
        imports: &[&ItemUse],
        locals: &BTreeSet<String>,
    ) -> Result<(), (usize, String)> {
        let mut entries = Vec::new();
        let mut previous = None;
        let mut changed = false;
        let mut start = 0;
        let mut end = 0;
        for (index, import) in imports.iter().enumerate() {
            let range = import.span().byte_range();
            let line = import.span().start().line;
            let groups = import_groups(&import.tree, locals);
            let group = groups.first().copied();
            let needs_split =
                groups.len() > 1 || overindented_lines(import, &self.lines).next().is_some();
            let needs_path = repeated_super(&import.tree).is_some();
            if let Some(group) = group {
                if let Some((previous_group, previous_end)) = previous
                    && (previous_group > group
                        || previous_group < group
                            && !has_blank_line(&self.lines, previous_end, line))
                {
                    changed = true;
                }
                previous = Some((group, import.semi_token.span.end().line));
            }
            let next = imports
                .get(index + 1)
                .map(|next| next.span().byte_range().start);
            let trailing = self.trailing_comment(range.end, next);
            let line_start = self.line_start(range.start);
            let original_indent = self.source[line_start..range.start]
                .chars()
                .take_while(|character| matches!(character, ' ' | '\t'))
                .collect::<String>();
            let leading = if index == 0 {
                start = if self.source[line_start..range.start].trim().is_empty() {
                    line_start
                } else {
                    range.start
                };
                ""
            } else {
                &self.source[end..range.start]
            };
            end = trailing;
            let body = deindent(&self.source[range.clone()], &original_indent);
            let imports = if needs_split || needs_path {
                changed = true;
                rewrite_import(
                    import,
                    &self.source[range.clone()],
                    range.start,
                    needs_split,
                    locals,
                    self.contexts,
                    &self.inline_modules,
                )
                .map_err(|message| (line, message))?
            } else {
                vec![(group, body)]
            };
            let mut imports = imports.into_iter().peekable();
            let mut leading = leading.trim().to_owned();
            while let Some((group, mut body)) = imports.next() {
                if imports.peek().is_none() {
                    body.push_str(&self.source[range.end..trailing]);
                }
                if !leading.is_empty() {
                    body = format!("{leading}\n{body}");
                    leading.clear();
                }
                entries.push((group, body));
            }
        }
        if !changed {
            return Ok(());
        }
        entries.sort_by_key(|(group, _)| *group);
        let mut rendered = String::new();
        let mut previous = None;
        for (group, body) in entries {
            if group != previous && !rendered.is_empty() {
                rendered.push('\n');
            }
            rendered.push_str(&body);
            rendered.push('\n');
            previous = group;
        }
        let line = imports
            .first()
            .map_or(1, |import| import.span().start().line);
        let line_start = self.line_start(start);
        let starts_inline = line_start != start;
        let mut indent: String = self.source[line_start..]
            .chars()
            .take_while(|character| matches!(character, ' ' | '\t'))
            .collect();
        if starts_inline {
            indent.push_str(&" ".repeat(INDENT_WIDTH));
        }
        let formatted = format_at_indent(&rendered, &indent).map_err(|message| (line, message))?;
        let mut replacement = formatted
            .trim_end()
            .lines()
            .map(|line| {
                if line.is_empty() {
                    String::new()
                } else {
                    format!("{indent}{line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        if starts_inline {
            replacement.insert(0, '\n');
        }
        if self.source[end..]
            .lines()
            .next()
            .is_some_and(|tail| !tail.trim().is_empty())
        {
            replacement.push('\n');
        }
        self.edits.push((start..end, replacement));
        Ok(())
    }

    fn line_start(&self, position: usize) -> usize {
        self.source[..position]
            .rfind('\n')
            .map_or(0, |index| index + 1)
    }

    fn trailing_comment(&self, end: usize, next: Option<usize>) -> usize {
        let tail = &self.source[end..next.unwrap_or(self.source.len())];
        let mut attached = 0;
        loop {
            let rest = tail[attached..].trim_start_matches([' ', '\t']);
            if rest.starts_with("//") {
                return end + tail.len() - rest.len() + rest.lines().next().map_or(0, str::len);
            }
            let Some(comment) = rest.strip_prefix("/*") else {
                return end + attached;
            };
            let mut depth = 1;
            let mut rest_of_comment = comment;
            while depth != 0 {
                let Some(index) = rest_of_comment.find(['/', '*']) else {
                    return end + attached;
                };
                rest_of_comment = &rest_of_comment[index..];
                if rest_of_comment.starts_with("/*") {
                    depth += 1;
                    rest_of_comment = &rest_of_comment[2..];
                } else if rest_of_comment.starts_with("*/") {
                    depth -= 1;
                    rest_of_comment = &rest_of_comment[2..];
                } else {
                    rest_of_comment = &rest_of_comment[1..];
                }
            }
            attached = tail.len() - rest_of_comment.len();
        }
    }
}

impl<'ast> Visit<'ast> for Fixer<'_> {
    fn visit_file(&mut self, file: &'ast File) {
        self.inspect(file.items.iter().map(Some));
        visit::visit_file(self, file);
    }

    fn visit_item_mod(&mut self, module: &'ast ItemMod) {
        if let Some((_, items)) = &module.content {
            self.inline_modules
                .push((!self.in_block).then(|| module.ident.to_string()));
            let previous = std::mem::replace(&mut self.in_block, false);
            self.inspect(items.iter().map(Some));
            visit::visit_item_mod(self, module);
            self.in_block = previous;
            self.inline_modules.pop();
        }
    }

    fn visit_block(&mut self, block: &'ast Block) {
        let previous = std::mem::replace(&mut self.in_block, true);
        self.inspect(block.stmts.iter().map(|stmt| match stmt {
            Stmt::Item(item) => Some(item),
            _ => None,
        }));
        visit::visit_block(self, block);
        self.in_block = previous;
    }
}

pub(crate) fn deindent(source: &str, indent: &str) -> String {
    source
        .lines()
        .map(|line| line.strip_prefix(indent).unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_at_indent(source: &str, indent: &str) -> Result<String, String> {
    let depth = indentation(indent) / INDENT_WIDTH;
    let wrapped = format!(
        "{}{source}{}",
        "mod imports {\n".repeat(depth),
        "}\n".repeat(depth)
    );
    let formatted = rustfmt(&wrapped, None)?;
    let lines: Vec<_> = formatted.lines().collect();
    let body = lines
        .get(depth..lines.len().saturating_sub(depth))
        .ok_or("rustfmt did not return the import block")?;
    Ok(deindent(
        &body.join("\n"),
        &" ".repeat(depth * INDENT_WIDTH),
    ))
}

pub(crate) fn rustfmt(source: &str, config: Option<&str>) -> Result<String, String> {
    let mut command = Command::new("rustfmt");
    if let Some(config) = config {
        command.args(["--config", config]);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot run rustfmt: {error}"))?;
    let mut input = child.stdin.take().ok_or("cannot open rustfmt input")?;
    input
        .write_all(source.as_bytes())
        .map_err(|error| format!("cannot send imports to rustfmt: {error}"))?;
    drop(input);
    let output = child
        .wait_with_output()
        .map_err(|error| format!("cannot read rustfmt output: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "rustfmt could not format imports: {}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| format!("invalid rustfmt output: {error}"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use crate::policy::check;

    use super::fix;

    #[test]
    fn fixes_grouping_indentation_and_parent_paths_together() -> Result<(), (usize, String)> {
        let source = r#"
mod outer {
    mod middle {
        mod inner {
            use super::{Item, super::Other};
            use steel_utils::BlockPos; // A sibling Steel crate.
            // This attribute and comment belong to the next import.
            #[cfg(unix)]
            use std::io;
            use serde::{de::{value::{
                        MapDeserializer,
                        SeqDeserializer,
                    }}};
            use {crate::World, tracing::info};
        }
    }
}
"#;
        let contexts = BTreeSet::from([vec![Some("world".to_owned())]]);
        let fixed = fix(source, Some(&contexts))?;
        assert!(check(&fixed).is_empty(), "{fixed}");
        assert!(fixed.contains("use crate::world::outer::Other;"));
        assert!(fixed.contains("use super::Item;"));
        assert!(fixed.contains("// This attribute and comment belong to the next import.\n            #[cfg(unix)]\n            use std::io;"));
        assert!(fixed.contains("use steel_utils::BlockPos; // A sibling Steel crate."));
        assert!(check(&super::rustfmt(&fixed, None).map_err(|message| (1, message))?).is_empty());
        assert_eq!(fix(&fixed, Some(&contexts))?, fixed);
        Ok(())
    }

    #[test]
    fn checks_all_module_contexts_before_replacing_super() {
        let source = "mod outer { mod inner { use super::super::Item; } }";
        let contexts = BTreeSet::from([vec![Some("first".into())], vec![Some("second".into())]]);
        assert!(
            matches!(fix(source, Some(&contexts)), Err((1, message)) if message.contains("multiple modules"))
        );
    }

    #[test]
    fn keeps_grouped_self_in_the_type_namespace() -> Result<(), (usize, String)> {
        let source = "#[cfg(unix)]\npub use {std::io::{self as reader}, crate::Local as _};\n";
        let fixed = fix(source, None)?;
        assert_eq!(
            fixed,
            "#[cfg(unix)]\npub use std::io::{self as reader};\n\n#[cfg(unix)]\npub use crate::Local as _;\n"
        );
        Ok(())
    }

    #[test]
    fn keeps_an_inline_block_comment_with_its_import() -> Result<(), (usize, String)> {
        let source = "use steel_utils::BlockPos; /* Position type. */\nuse std::io;\n";
        let fixed = fix(source, None)?;
        assert_eq!(
            fixed,
            "use std::io;\n\nuse steel_utils::BlockPos; /* Position type. */\n"
        );
        Ok(())
    }
}

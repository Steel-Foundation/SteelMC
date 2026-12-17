use std::cmp::Ordering;
use std::collections::BTreeSet;

use proc_macro2::Span;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Block, File, Item, ItemMod, ItemUse, Stmt, UseTree};

pub(crate) const INDENT_WIDTH: usize = 4;
const MAX_USE_INDENT: usize = 2 * INDENT_WIDTH;
pub(crate) const REPEATED_SUPER: &str = "use at most one `super` per import path";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Group {
    Standard,
    External,
    Steel,
    Local,
}

impl Group {
    pub(crate) fn for_root(root: &str, local_modules: &BTreeSet<String>) -> Self {
        match root {
            "alloc" | "core" | "std" => Self::Standard,
            "crate" | "self" | "super" => Self::Local,
            _ if local_modules.contains(root) => Self::Local,
            "steel" => Self::Steel,
            _ if root.starts_with("steel_") => Self::Steel,
            _ => Self::External,
        }
    }
}

pub fn check(source: &str) -> Vec<(usize, String)> {
    let file = match syn::parse_file(source) {
        Ok(file) => file,
        Err(error) => {
            return vec![(
                error.span().start().line,
                format!("cannot parse Rust source: {error}"),
            )];
        }
    };
    let mut policy = Policy {
        source: source_without_preamble(source, &file),
        lines: source.lines().collect(),
        errors: Vec::new(),
    };
    policy.visit_file(&file);
    policy.errors.sort_by_key(|(line, _)| *line);
    policy.errors
}

struct Policy<'src> {
    source: &'src str,
    lines: Vec<&'src str>,
    errors: Vec<(usize, String)>,
}

impl Policy<'_> {
    fn check_import_order<'ast>(
        &mut self,
        items: impl Iterator<Item = Option<&'ast Item>> + Clone,
    ) {
        let local_modules = local_modules(items.clone());
        let mut previous = None;
        for item in items {
            let Some(Item::Use(import)) = item else {
                previous = None;
                continue;
            };
            let groups = import_groups(&import.tree, &local_modules);
            let line = import.use_token.span.start().line;
            if groups.len() > 1 {
                self.errors.push((
                    line,
                    "split imports from different groups into separate `use` statements".into(),
                ));
            }
            let (Some(&first), Some(&last)) = (groups.first(), groups.last()) else {
                continue;
            };
            if let Some((previous_group, previous_end)) = previous
                && let Some(message) = group_separator_error(
                    previous_group,
                    first,
                    &self.source[previous_end..import.span().byte_range().start],
                )
            {
                self.errors.push((line, message.into()));
            }
            previous = Some((last, import.semi_token.span.byte_range().end));
        }
    }

    fn check_indent(&mut self, import: &ItemUse) {
        for line in overindented_lines(import, &self.lines) {
            self.errors
                .push((line, "indent at most two levels from the `use` line".into()));
        }
    }
}

impl<'ast> Visit<'ast> for Policy<'_> {
    fn visit_file(&mut self, file: &'ast File) {
        self.check_import_order(file.items.iter().map(Some));
        visit::visit_file(self, file);
    }

    fn visit_item_mod(&mut self, module: &'ast ItemMod) {
        if let Some((_, items)) = &module.content {
            self.check_import_order(items.iter().map(Some));
        }
        visit::visit_item_mod(self, module);
    }

    fn visit_block(&mut self, block: &'ast Block) {
        self.check_import_order(block.stmts.iter().map(|stmt| match stmt {
            Stmt::Item(item) => Some(item),
            _ => None,
        }));
        visit::visit_block(self, block);
    }

    fn visit_item_use(&mut self, import: &'ast ItemUse) {
        self.check_indent(import);
        if let Some(span) = repeated_super(&import.tree) {
            self.errors.push((span.start().line, REPEATED_SUPER.into()));
        }
    }
}

pub(crate) fn indentation(line: &str) -> usize {
    line.bytes()
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .fold(0, |width, byte| match byte {
            b'\t' => width + (INDENT_WIDTH - width % INDENT_WIDTH),
            _ => width + 1,
        })
}

pub(crate) fn local_modules<'ast>(
    items: impl Iterator<Item = Option<&'ast Item>>,
) -> BTreeSet<String> {
    items
        .filter_map(|item| match item {
            Some(Item::Mod(module)) => Some(module.ident.to_string()),
            _ => None,
        })
        .collect()
}

pub(crate) fn group_separator_error(
    previous_group: Group,
    group: Group,
    gap: &str,
) -> Option<&'static str> {
    match (previous_group.cmp(&group), blank_lines(gap)) {
        (Ordering::Greater, _) => {
            Some("order consecutive imports as standard library, third-party, Steel, then local")
        }
        (Ordering::Equal, 0) | (Ordering::Less, 1) => None,
        (Ordering::Equal, _) => Some("remove blank lines within an import group"),
        (Ordering::Less, 0) => Some("add a blank line between import groups"),
        (Ordering::Less, _) => Some("use exactly one blank line between import groups"),
    }
}

fn blank_lines(mut gap: &str) -> usize {
    let mut blank = false;
    let mut count = 0;
    while let Some(character) = gap.chars().next() {
        if gap.starts_with("//") {
            gap = gap.find('\n').map_or("", |newline| &gap[newline..]);
            blank = false;
        } else if let Some(remainder) = after_block_comment(gap) {
            gap = remainder;
            blank = false;
        } else {
            count += usize::from(character == '\n' && blank);
            blank = character == '\n' || (blank && character.is_whitespace());
            gap = &gap[character.len_utf8()..];
        }
    }
    count
}

pub(crate) fn after_block_comment(source: &str) -> Option<&str> {
    let mut remainder = source.strip_prefix("/*")?;
    let mut depth = 1;
    while depth != 0 {
        let delimiter = remainder.find(['/', '*'])?;
        remainder = &remainder[delimiter..];
        if let Some(after) = remainder.strip_prefix("/*") {
            depth += 1;
            remainder = after;
        } else if let Some(after) = remainder.strip_prefix("*/") {
            depth -= 1;
            remainder = after;
        } else {
            remainder = &remainder[1..];
        }
    }
    Some(remainder)
}

pub(crate) fn source_without_preamble<'src>(source: &'src str, file: &File) -> &'src str {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    file.shebang
        .as_deref()
        .and_then(|line| source.strip_prefix(line))
        .unwrap_or(source)
}

pub(crate) fn overindented_lines<'src>(
    import: &ItemUse,
    lines: &'src [&'src str],
) -> impl Iterator<Item = usize> + 'src {
    let first = import.use_token.span.start().line;
    let last = import.semi_token.span.end().line;
    let max = indentation(lines[first - 1]) + MAX_USE_INDENT;
    lines[first..last]
        .iter()
        .enumerate()
        .filter_map(move |(index, line)| {
            (!line.trim().is_empty() && indentation(line) > max).then_some(first + index + 1)
        })
}

pub(crate) fn import_groups(tree: &UseTree, local_modules: &BTreeSet<String>) -> BTreeSet<Group> {
    let mut groups = BTreeSet::new();
    collect_groups(tree, local_modules, &mut groups);
    groups
}

fn collect_groups(tree: &UseTree, local_modules: &BTreeSet<String>, groups: &mut BTreeSet<Group>) {
    let root = match tree {
        UseTree::Path(path) => &path.ident,
        UseTree::Name(name) => &name.ident,
        UseTree::Rename(rename) => &rename.ident,
        UseTree::Glob(_) => return,
        UseTree::Group(group) => {
            for tree in &group.items {
                collect_groups(tree, local_modules, groups);
            }
            return;
        }
    };
    groups.insert(Group::for_root(&root.to_string(), local_modules));
}

pub(crate) fn repeated_super(tree: &UseTree) -> Option<Span> {
    repeated_super_after(tree, false)
}

pub(crate) fn repeated_super_after(tree: &UseTree, already_seen: bool) -> Option<Span> {
    match tree {
        UseTree::Path(path) => {
            let is_super = path.ident == "super";
            if is_super && already_seen {
                return Some(path.ident.span());
            }
            repeated_super_after(&path.tree, already_seen || is_super)
        }
        UseTree::Group(group) => group
            .items
            .iter()
            .find_map(|tree| repeated_super_after(tree, already_seen)),
        UseTree::Name(name) if already_seen && name.ident == "super" => Some(name.ident.span()),
        UseTree::Rename(rename) if already_seen && rename.ident == "super" => {
            Some(rename.ident.span())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::check;

    #[test]
    fn orders_imports_within_each_scope() {
        let source = r#"
use core::mem;

use third_party::Item;

use steel_utils::BlockPos;

use crate::World;

mod local;

pub use local::Item;
pub use steel_utils::Identifier;
pub use std::io;

fn example() {
    use {steel::Server, serde::Serialize};
    use std::sync::Arc;
}
"#;
        let lines: Vec<_> = check(source).into_iter().map(|(line, _)| line).collect();
        assert_eq!(lines, [13, 14, 17, 18]);
    }

    #[test]
    fn requires_a_blank_line_before_the_next_groups_attributes() {
        let source = r#"
use std::io;
#[cfg(unix)]
use tracing::info;

// Position types shared with Steel.
use steel_utils::BlockPos;

use crate::World;
"#;
        assert_eq!(
            check(source),
            [(4, "add a blank line between import groups".into())]
        );
    }

    #[test]
    fn rejects_extra_import_separators() {
        let source = "use std::io;\n\nuse std::mem;\n\n\nuse steel_utils::BlockPos;\n";
        assert_eq!(
            check(source),
            [
                (3, "remove blank lines within an import group".into()),
                (6, "use exactly one blank line between import groups".into()),
            ]
        );
    }

    #[test]
    fn ignores_blank_lines_inside_block_comments() {
        let source = "use std::io; /* A comment.\n\n/* A nested comment. */ */\nuse std::mem;\n";
        assert!(check(source).is_empty());
    }

    #[test]
    fn detects_repeated_super_across_group_boundaries() {
        let source = r#"
mod outer {
    mod inner {
        use super::{Item, super::{Other as _}};
        use {super::One, super::Two};
        let_not_an_import!("use super::super::three;");
    }
}
"#;
        let errors = check(source);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].0, 4);
    }

    #[test]
    fn measures_spaces_and_tabs_from_the_use_line() {
        let source = concat!(
            "mod outer {\n",
            "    fn inner() {\n",
            "        use foo::{\n",
            "            bar::{\n",
            "\t\t\t\tOkay,\n",
            "                 TooDeep,\n",
            "            },\n",
            "        };\n",
            "    }\n",
            "}\n",
        );
        let errors = check(source);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].0, 6);
    }
}

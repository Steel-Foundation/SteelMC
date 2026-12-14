//! Collects call sites and describes their positions in the Java syntax tree.

use tree_sitter::Node;

use crate::model::JavaFile;

#[derive(Clone, Copy)]
pub enum CallKind {
    Super,
    /// `Name.super.m()`, with the qualifier node.
    InterfaceSuper(Node<'static>),
    /// Unqualified `m()` or `this.m()`.
    This,
}

pub struct CallSite {
    pub node: Node<'static>,
    pub kind: CallKind,
    pub name: String,
    pub args: Vec<Node<'static>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Only,
    First,
    Middle,
    Last,
}

/// Where a super call sits in its body, which decides whether a Steel port
/// can model the override as a pre/post hook or needs to replace it.
#[derive(Debug, Clone, Copy)]
pub struct CallShape {
    pub position: Position,
    pub conditional: bool,
    pub in_lambda: bool,
    pub after_early_return: bool,
}

impl CallShape {
    pub fn describe(self) -> String {
        let mut parts = vec![match self.position {
            Position::Only => "only statement",
            Position::First => "first",
            Position::Middle => "middle",
            Position::Last => "last",
        }];
        if self.conditional {
            parts.push("conditional");
        }
        if self.after_early_return {
            parts.push("after early return");
        }
        if self.in_lambda {
            parts.push("in lambda");
        }
        parts.join(", ")
    }
}

pub fn collect_calls(file: &JavaFile, body: Node<'static>) -> Vec<CallSite> {
    let mut out = Vec::new();
    visit_own_code(body, &mut |node| {
        if node.kind() != "method_invocation" {
            return;
        }
        let Some(name) = node.child_by_field_name("name") else {
            return;
        };
        let object = node.child_by_field_name("object");
        let mut cursor = node.walk();
        let has_qualified_super = node
            .children(&mut cursor)
            .any(|child| child.kind() == "super");
        let kind = match object {
            None => CallKind::This,
            Some(object) if object.kind() == "this" => CallKind::This,
            Some(object) if object.kind() == "super" => CallKind::Super,
            Some(object) if has_qualified_super => CallKind::InterfaceSuper(object),
            Some(_) => return,
        };
        let args = argument_nodes(node);
        out.push(CallSite {
            node,
            kind,
            name: file.text(name).to_owned(),
            args,
        });
    });
    out
}

/// Visits nodes that run with the body's `this`, skipping anonymous and
/// local class bodies.
pub(super) fn visit_own_code(node: Node<'static>, visit: &mut dyn FnMut(Node<'static>)) {
    visit(node);
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if is_foreign_scope(child) {
            continue;
        }
        visit_own_code(child, visit);
    }
}

fn is_foreign_scope(node: Node) -> bool {
    matches!(
        node.kind(),
        "class_body"
            | "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration"
    )
}

fn is_comment(node: Node) -> bool {
    matches!(node.kind(), "line_comment" | "block_comment")
}

pub fn call_shape(call: Node<'static>, body: Node<'static>) -> CallShape {
    let mut conditional = false;
    let mut in_lambda = false;
    let mut child = call;
    while let Some(parent) = child.parent() {
        if parent.id() == body.id() {
            break;
        }
        let field = field_of(parent, child);
        match parent.kind() {
            "if_statement" | "ternary_expression" | "while_statement" | "for_statement" => {
                conditional |= !matches!(field, Some("condition" | "init"));
            }
            "enhanced_for_statement" | "switch_expression" | "switch_statement" => {
                conditional |= field == Some("body");
            }
            "catch_clause" => conditional = true,
            "binary_expression" => {
                let operator = parent
                    .child_by_field_name("operator")
                    .map(|operator| operator.kind());
                conditional |= matches!(operator, Some("&&" | "||")) && field == Some("right");
            }
            "lambda_expression" => in_lambda = true,
            _ => {}
        }
        child = parent;
    }

    let statements: Vec<Node<'static>> = {
        let mut cursor = body.walk();
        body.named_children(&mut cursor)
            .filter(|child| !is_comment(*child))
            .collect()
    };
    let index = statements
        .iter()
        .position(|statement| statement.id() == child.id())
        .unwrap_or(0);
    let position = match (statements.len(), index) {
        (1, _) => Position::Only,
        (_, 0) => Position::First,
        (len, index) if index + 1 == len => Position::Last,
        _ => Position::Middle,
    };
    let after_early_return = statements[..index]
        .iter()
        .any(|statement| contains_exit(*statement));
    CallShape {
        position,
        conditional,
        in_lambda,
        after_early_return,
    }
}

fn field_of(parent: Node<'static>, child: Node<'static>) -> Option<&'static str> {
    let mut cursor = parent.walk();
    for (index, candidate) in parent.children(&mut cursor).enumerate() {
        if candidate.id() == child.id() {
            return u32::try_from(index)
                .ok()
                .and_then(|index| parent.field_name_for_child(index));
        }
    }
    None
}

fn contains_exit(node: Node) -> bool {
    if matches!(node.kind(), "return_statement" | "throw_statement") {
        return true;
    }
    if is_foreign_scope(node) || node.kind() == "lambda_expression" {
        return false;
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor).any(contains_exit)
}

pub(super) fn argument_nodes(invocation: Node<'static>) -> Vec<Node<'static>> {
    invocation
        .child_by_field_name("arguments")
        .map_or_default(|list| {
            let mut cursor = list.walk();
            list.named_children(&mut cursor)
                .filter(|child| !is_comment(*child))
                .collect()
        })
}

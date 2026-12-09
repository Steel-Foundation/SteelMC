//! Infers expression types from the Java syntax tree and visible declarations.

use tree_sitter::Node;

use crate::model::{JavaFile, MethodDecl, TypeDecl};
use crate::source::{base_type_text, erase};

use super::Resolver;
use super::primitives::{promote, unary_numeric_type};
use super::syntax::{CallKind, argument_nodes, collect_calls, visit_own_code};

/// An inferred argument type: erased simple name plus what is needed to
/// resolve it for subtype checks.
pub(super) struct ArgType {
    pub(super) erased: String,
    pub(super) written: String,
    pub(super) ctx: Option<&'static TypeDecl>,
}

impl ArgType {
    fn primitive(name: &str) -> Self {
        Self {
            erased: name.to_owned(),
            written: name.to_owned(),
            ctx: None,
        }
    }
}

impl Resolver<'_> {
    /// Like [`Self::infer_raw`], with type variables replaced by their bound.
    pub(super) fn infer(
        &self,
        node: Node<'static>,
        decl: &MethodDecl,
        owner: &'static TypeDecl,
    ) -> Option<ArgType> {
        let mut value = self.infer_raw(node, decl, owner)?;
        if value.erased == "*"
            && let Some(bound) = decl.bound_of(&value.written)
        {
            value.erased = bound.rsplit('.').next().unwrap_or(bound).to_owned();
            value.written = bound.to_owned();
        }
        Some(value)
    }

    fn infer_raw(
        &self,
        node: Node<'static>,
        decl: &MethodDecl,
        owner: &'static TypeDecl,
    ) -> Option<ArgType> {
        let file = decl.file;
        let text = file.text(node);
        match node.kind() {
            "parenthesized_expression" => self.infer(node.named_child(0)?, decl, owner),
            "decimal_integer_literal"
            | "hex_integer_literal"
            | "octal_integer_literal"
            | "binary_integer_literal" => Some(ArgType::primitive(if text.ends_with(['l', 'L']) {
                "long"
            } else {
                "int"
            })),
            "decimal_floating_point_literal" | "hex_floating_point_literal" => {
                Some(ArgType::primitive(if text.ends_with(['f', 'F']) {
                    "float"
                } else {
                    "double"
                }))
            }
            "string_literal" | "text_block" => Some(ArgType::primitive("String")),
            "character_literal" => Some(ArgType::primitive("char")),
            "true" | "false" => Some(ArgType::primitive("boolean")),
            "null_literal" => Some(ArgType::primitive("null")),
            "class_literal" => Some(ArgType::primitive("Class")),
            "this" => Some(ArgType {
                erased: owner.name.clone(),
                written: owner.name.clone(),
                ctx: Some(owner),
            }),
            "cast_expression" | "object_creation_expression" => {
                let ty = node.child_by_field_name("type")?;
                Some(ArgType {
                    erased: erase(file, ty, &owner.type_params),
                    written: base_type_text(file, ty),
                    ctx: Some(owner),
                })
            }
            "identifier" => self.infer_name(text, node, decl, owner),
            "field_access" => {
                let object = node.child_by_field_name("object")?;
                let field = file.text(node.child_by_field_name("field")?);
                if object.kind() == "this" {
                    return self.field_type(field, owner);
                }
                let receiver = self.receiver_type(object, decl, owner)?;
                self.member_field(receiver, field)
            }
            "unary_expression" => {
                let operator = node.child_by_field_name("operator")?;
                if operator.kind() == "!" {
                    Some(ArgType::primitive("boolean"))
                } else {
                    let operand = self.infer(node.child_by_field_name("operand")?, decl, owner)?;
                    unary_numeric_type(&operand.erased).map(ArgType::primitive)
                }
            }
            "binary_expression" => {
                let operator = node.child_by_field_name("operator")?.kind();
                if matches!(
                    operator,
                    "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||" | "instanceof"
                ) {
                    return Some(ArgType::primitive("boolean"));
                }
                let left = self.infer(node.child_by_field_name("left")?, decl, owner)?;
                if matches!(operator, "<<" | ">>" | ">>>") {
                    return unary_numeric_type(&left.erased).map(ArgType::primitive);
                }
                let right = self.infer(node.child_by_field_name("right")?, decl, owner)?;
                if operator == "+" && (left.erased == "String" || right.erased == "String") {
                    return Some(ArgType::primitive("String"));
                }
                promote(&left.erased, &right.erased).map(ArgType::primitive)
            }
            "ternary_expression" => {
                self.infer(node.child_by_field_name("consequence")?, decl, owner)
            }
            "method_invocation" => {
                let calls = collect_calls(file, node);
                let Some(call) = calls.first().filter(|call| call.node.id() == node.id()) else {
                    return self.infer_foreign_call(node, decl, owner);
                };
                if !matches!(call.kind, CallKind::This) {
                    return None;
                }
                let view = self.hierarchy.view_from(owner);
                let slot = self
                    .choose_slot(&view, &call.name, &call.args, decl, owner)
                    .ok()?;
                let target = self.hierarchy.slots[slot].decls.first()?;
                Some(ArgType {
                    erased: target.return_type.clone(),
                    written: target.raw_return_type.clone(),
                    ctx: self.hierarchy.type_decl(&target.owner),
                })
            }
            _ => None,
        }
    }

    /// Calls in `decl` whose receiver is another object of a type that
    /// extends `Entity`: `(receiver type, method name, line)`.
    pub fn entity_receiver_calls(&self, decl: &'static MethodDecl) -> Vec<(String, String, usize)> {
        let Some(body) = decl.body else {
            return Vec::new();
        };
        let Some(owner) = self.source.load_fqn(&decl.owner) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        visit_own_code(body, &mut |node| {
            if node.kind() != "method_invocation" {
                return;
            }
            let (Some(object), Some(name)) = (
                node.child_by_field_name("object"),
                node.child_by_field_name("name"),
            ) else {
                return;
            };
            if matches!(object.kind(), "this" | "super") {
                return;
            }
            // Static calls name a type rather than evaluate to a value.
            let Some(receiver) = self
                .infer(object, decl, owner)
                .and_then(|value| self.source.resolve_type(value.ctx?, &value.written))
            else {
                return;
            };
            if self.source.ancestry(receiver).names.contains("Entity") {
                found.push((
                    receiver.display_name().to_owned(),
                    decl.file.text(name).to_owned(),
                    node.start_position().row + 1,
                ));
            }
        });
        found
    }

    /// Return type of a call on another receiver (`entity.position()`,
    /// `Vec3.atCenterOf(pos)`), using the same overload selection.
    fn infer_foreign_call(
        &self,
        node: Node<'static>,
        decl: &MethodDecl,
        owner: &'static TypeDecl,
    ) -> Option<ArgType> {
        let file = decl.file;
        let receiver = self.receiver_type(node.child_by_field_name("object")?, decl, owner)?;
        let name = file.text(node.child_by_field_name("name")?);
        let args = argument_nodes(node);
        let ancestry = &self.source.ancestry(receiver).types;
        if args.is_empty()
            && let Some((ty, component)) = ancestry.iter().find_map(|ty| {
                ty.record_components
                    .iter()
                    .find(|component| component.name == name)
                    .map(|component| (*ty, component))
            })
        {
            return Some(ArgType {
                erased: component.ty.clone(),
                written: component.raw_ty.clone(),
                ctx: Some(ty),
            });
        }
        // Most-derived first, skipping declarations they override.
        let mut candidates: Vec<(&'static MethodDecl, &'static MethodDecl)> = Vec::new();
        for ty in ancestry {
            for method in ty.methods.iter().filter(|method| method.name == name) {
                if !candidates.iter().any(|(seen, _)| seen.same_params(method)) {
                    candidates.push((method, method));
                }
            }
        }
        let target = self.pick_overload(candidates, &args, decl, owner).ok()?;
        Some(ArgType {
            erased: target.return_type.clone(),
            written: target.raw_return_type.clone(),
            ctx: self.source.load_fqn(&target.owner),
        })
        .filter(|ty| ty.erased != "*")
    }

    /// The type an expression evaluates to, or the type it names for static
    /// access (`EntityTypeTags.FALL_DAMAGE_IMMUNE`).
    fn receiver_type(
        &self,
        object: Node<'static>,
        decl: &MethodDecl,
        owner: &'static TypeDecl,
    ) -> Option<&'static TypeDecl> {
        if let Some(value) = self.infer(object, decl, owner) {
            return value
                .ctx
                .and_then(|ctx| self.source.resolve_type(ctx, &value.written));
        }
        if matches!(
            object.kind(),
            "identifier" | "field_access" | "scoped_identifier"
        ) {
            return self.source.resolve_type(owner, decl.file.text(object));
        }
        None
    }

    fn member_field(&self, receiver: &'static TypeDecl, name: &str) -> Option<ArgType> {
        self.source.ancestry(receiver).types.iter().find_map(|ty| {
            let field = ty
                .fields
                .iter()
                .find(|field| field.names.iter().any(|field_name| field_name == name))
                .map(|field| (field.ty.as_str(), field.raw_ty.as_str()));
            let component = ty
                .record_components
                .iter()
                .find(|component| component.name == name)
                .map(|component| (component.ty.as_str(), component.raw_ty.as_str()));
            field.or(component).map(|(erased, written)| ArgType {
                erased: erased.to_owned(),
                written: written.to_owned(),
                ctx: Some(*ty),
            })
        })
    }

    fn infer_name(
        &self,
        name: &str,
        usage: Node<'static>,
        decl: &MethodDecl,
        owner: &'static TypeDecl,
    ) -> Option<ArgType> {
        let file = decl.file;
        let mut best: Option<(usize, LocalDecl)> = None;
        if let Some(body) = decl.body {
            visit_own_code(body, &mut |node| {
                if node.start_byte() >= usage.start_byte() {
                    return;
                }
                let Some(declared_type) = local_declaration_type(file, node, name) else {
                    return;
                };
                let in_scope = declaration_scope(node)
                    .is_some_and(|scope| scope.byte_range().contains(&usage.start_byte()));
                if in_scope && best.is_none_or(|(start, _)| node.start_byte() > start) {
                    best = Some((node.start_byte(), declared_type));
                }
            });
        }
        if let Some((_, declared)) = best {
            let LocalDecl::Typed(ty) = declared else {
                return None;
            };
            return Some(ArgType {
                erased: erase(file, ty, &owner.type_params),
                written: base_type_text(file, ty),
                ctx: Some(owner),
            });
        }
        if let Some(param) = decl.params.iter().find(|param| param.name == name) {
            return Some(ArgType {
                erased: param.ty.clone(),
                written: param.raw_ty.clone(),
                ctx: Some(owner),
            });
        }
        self.field_type(name, owner)
    }

    fn field_type(&self, name: &str, owner: &'static TypeDecl) -> Option<ArgType> {
        let start = self
            .hierarchy
            .class_index(&owner.fqn)
            .unwrap_or(self.hierarchy.classes.len());
        self.hierarchy.classes[start.min(self.hierarchy.classes.len())..]
            .iter()
            .chain(self.hierarchy.interfaces.iter())
            .find_map(|ty| {
                ty.fields
                    .iter()
                    .find(|field| field.names.iter().any(|field_name| field_name == name))
                    .map(|field| ArgType {
                        erased: field.ty.clone(),
                        written: field.raw_ty.clone(),
                        ctx: Some(*ty),
                    })
            })
    }
}

/// A local variable declaration found while inferring a name.
#[derive(Clone, Copy)]
enum LocalDecl {
    Typed(Node<'static>),
    /// Lambda parameters and `var`: they shadow outer names but have no
    /// written type.
    Untyped,
}

/// If `node` declares a local named `name`, returns how it is typed.
fn local_declaration_type(file: &JavaFile, node: Node<'static>, name: &str) -> Option<LocalDecl> {
    let typed =
        |ty: Option<Node<'static>>| match ty.filter(|type_node| file.text(*type_node) != "var") {
            Some(ty) => LocalDecl::Typed(ty),
            None => LocalDecl::Untyped,
        };
    match node.kind() {
        "local_variable_declaration" | "resource" => {
            let mut cursor = node.walk();
            let declares = node
                .children_by_field_name("declarator", &mut cursor)
                .filter_map(|declarator| declarator.child_by_field_name("name"))
                .any(|declared_name| file.text(declared_name) == name)
                || node
                    .child_by_field_name("name")
                    .is_some_and(|declared_name| file.text(declared_name) == name);
            declares.then(|| typed(node.child_by_field_name("type")))
        }
        "enhanced_for_statement" | "catch_formal_parameter" | "instanceof_expression" => {
            let declared = node.child_by_field_name("name")?;
            (file.text(declared) == name).then(|| {
                let ty = match node.kind() {
                    "instanceof_expression" => node.child_by_field_name("right"),
                    "catch_formal_parameter" => {
                        let mut cursor = node.walk();
                        node.named_children(&mut cursor)
                            .find(|child| child.kind() == "catch_type")
                            .and_then(|child| child.named_child(0))
                    }
                    _ => node.child_by_field_name("type"),
                };
                typed(ty)
            })
        }
        "type_pattern" => {
            let mut cursor = node.walk();
            let children: Vec<Node<'static>> = node.named_children(&mut cursor).collect();
            let declared = children.iter().find(|child| child.kind() == "identifier")?;
            (file.text(*declared) == name).then(|| typed(children.first().copied()))
        }
        "lambda_expression" => {
            let params = node.child_by_field_name("parameters")?;
            let declares = if params.kind() == "identifier" {
                file.text(params) == name
            } else {
                let mut cursor = params.walk();
                params.named_children(&mut cursor).any(|param| {
                    let ident = if param.kind() == "identifier" {
                        Some(param)
                    } else {
                        param.child_by_field_name("name")
                    };
                    ident.is_some_and(|name_node| file.text(name_node) == name)
                })
            };
            declares.then_some(LocalDecl::Untyped)
        }
        _ => None,
    }
}

/// Region a local declared by `node` is visible in. Pattern variables are
/// flow scoped (`if (!(x instanceof T t)) return; t.use();`), approximated by
/// the block around their statement.
fn declaration_scope(node: Node<'static>) -> Option<Node<'static>> {
    if !matches!(node.kind(), "instanceof_expression" | "type_pattern") {
        return node.parent();
    }
    let mut current = node;
    while let Some(parent) = current.parent() {
        if matches!(
            parent.kind(),
            "block"
                | "constructor_body"
                | "switch_block_statement_group"
                | "switch_rule"
                | "lambda_expression"
        ) {
            return Some(parent);
        }
        current = parent;
    }
    None
}

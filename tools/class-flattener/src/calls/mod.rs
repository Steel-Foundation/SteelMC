//! Finds `super.m()`, `I.super.m()`, `this.m()`/`m()` and constructor
//! invocations inside a body and resolves them against the flattened
//! hierarchy.
//!
//! Overloads are chosen by arity first, then by lightweight argument typing
//! (literals, locals, parameters, fields, casts, `new`, and `this` calls).
//! When that is not enough the call is reported as ambiguous instead of
//! guessed.

mod inference;
mod overloads;
mod primitives;
mod syntax;

use std::ptr;

use tree_sitter::Node;

use crate::hierarchy::{Hierarchy, Implementation, View};
use crate::model::{MethodDecl, TypeDecl, TypeKind};
use crate::source::SourceTree;

use syntax::argument_nodes;
pub use syntax::{CallKind, CallSite, call_shape, collect_calls};

pub enum CallOutcome {
    Super(Implementation),
    /// A `this` call whose runtime target is overridden below the caller.
    Dispatch(Implementation),
    /// A `this` call that runs what the caller sees.
    Direct,
    Ambiguous(Vec<usize>),
    /// Not a member of the flattened hierarchy (outer class, static import,
    /// or a supertype outside the source tree).
    Unresolved,
}

pub enum CtorOutcome {
    Resolved(&'static MethodDecl),
    /// A record's implicit canonical constructor.
    ImplicitCanonical(&'static TypeDecl),
    NotFound,
    /// The superclass declares no constructor.
    ImplicitDefault(&'static TypeDecl),
    Ambiguous(Vec<&'static MethodDecl>),
    /// The superclass is outside the source tree.
    External,
}

pub struct CtorCall {
    /// `None` for an implicit `super()`.
    pub node: Option<Node<'static>>,
    pub is_super: bool,
    pub outcome: CtorOutcome,
}

pub struct Resolver<'a> {
    pub source: &'a SourceTree,
    pub hierarchy: &'a Hierarchy,
}

impl Resolver<'_> {
    pub fn resolve_call(&self, decl: &'static MethodDecl, call: &CallSite) -> CallOutcome {
        let Some(owner) = self.hierarchy.type_decl(&decl.owner) else {
            return CallOutcome::Unresolved;
        };
        let view = match call.kind {
            CallKind::Super => match self.hierarchy.class_index(&owner.fqn) {
                Some(class_index) => self.hierarchy.super_view(class_index),
                None => return CallOutcome::Unresolved,
            },
            CallKind::InterfaceSuper(qualifier) => {
                let written = owner.file.text(qualifier);
                let Some(interface) = self
                    .source
                    .resolve_type(owner, written)
                    .and_then(|interface| self.hierarchy.type_decl(&interface.fqn))
                else {
                    return CallOutcome::Unresolved;
                };
                self.hierarchy.interface_super_view(interface, &owner.fqn)
            }
            CallKind::This => self.hierarchy.view_from(owner),
        };

        let slot = match self.choose_slot(&view, &call.name, &call.args, decl, owner) {
            Ok(slot) => slot,
            Err(candidates) if candidates.is_empty() => return CallOutcome::Unresolved,
            Err(candidates) => return CallOutcome::Ambiguous(candidates),
        };
        let implementation = self
            .hierarchy
            .implementation(&self.hierarchy.slots[slot], &view);
        match call.kind {
            CallKind::Super | CallKind::InterfaceSuper(_) => CallOutcome::Super(implementation),
            CallKind::This => {
                let slot_ref = &self.hierarchy.slots[slot];
                if slot_ref.is_static || slot_ref.decls.iter().all(|decl| decl.mods.is_private) {
                    return CallOutcome::Direct;
                }
                let actual = self.hierarchy.effective(slot_ref);
                if same_implementation(&implementation, &actual) {
                    CallOutcome::Direct
                } else {
                    CallOutcome::Dispatch(actual)
                }
            }
        }
    }

    /// Resolves the explicit or implicit `this(...)`/`super(...)` of a
    /// constructor.
    pub fn resolve_constructor_call(&self, ctor: &'static MethodDecl) -> Option<CtorCall> {
        let owner = self.hierarchy.type_decl(&ctor.owner)?;
        let body = ctor.body?;
        let mut cursor = body.walk();
        let explicit = body
            .named_children(&mut cursor)
            .find(|statement| statement.kind() == "explicit_constructor_invocation");
        let is_super = explicit
            .and_then(|invocation| invocation.child_by_field_name("constructor"))
            .is_none_or(|keyword| keyword.kind() == "super");

        if !is_super {
            let candidates: Vec<&'static MethodDecl> = owner
                .constructors
                .iter()
                .filter(|candidate| !ptr::eq(*candidate, ctor))
                .collect();
            let args = explicit.map_or_default(argument_nodes);
            let mut outcome = self.choose_constructor(&candidates, &args, ctor, owner);
            if matches!(outcome, CtorOutcome::NotFound)
                && owner.kind == TypeKind::Record
                && args.len() == owner.record_components.len()
            {
                outcome = CtorOutcome::ImplicitCanonical(owner);
            }
            return Some(CtorCall {
                node: explicit,
                is_super,
                outcome,
            });
        }

        // Enums, records and classes without `extends` chain to JDK types.
        if !matches!(owner.kind, TypeKind::Class) || owner.superclass.is_none() {
            return None;
        }
        let class_index = self.hierarchy.class_index(&owner.fqn)?;
        let Some(superclass) = self.hierarchy.classes.get(class_index + 1) else {
            return Some(CtorCall {
                node: explicit,
                is_super,
                outcome: CtorOutcome::External,
            });
        };
        let args = explicit.map_or_default(argument_nodes);
        let outcome = if superclass.constructors.is_empty() {
            CtorOutcome::ImplicitDefault(superclass)
        } else {
            let candidates: Vec<&'static MethodDecl> = superclass.constructors.iter().collect();
            self.choose_constructor(&candidates, &args, ctor, owner)
        };
        Some(CtorCall {
            node: explicit,
            is_super,
            outcome,
        })
    }

    fn choose_constructor(
        &self,
        candidates: &[&'static MethodDecl],
        args: &[Node<'static>],
        ctx_decl: &MethodDecl,
        ctx_owner: &'static TypeDecl,
    ) -> CtorOutcome {
        let picked = self.pick_overload(
            candidates
                .iter()
                .map(|candidate| (*candidate, *candidate))
                .collect(),
            args,
            ctx_decl,
            ctx_owner,
        );
        match picked {
            Ok(decl) => CtorOutcome::Resolved(decl),
            Err(remaining) if remaining.is_empty() => CtorOutcome::NotFound,
            Err(remaining) => CtorOutcome::Ambiguous(remaining),
        }
    }

    fn choose_slot(
        &self,
        view: &View,
        name: &str,
        args: &[Node<'static>],
        ctx_decl: &MethodDecl,
        ctx_owner: &'static TypeDecl,
    ) -> Result<usize, Vec<usize>> {
        let candidates: Vec<(usize, &'static MethodDecl)> = self
            .hierarchy
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.name == name)
            .filter_map(|(index, slot)| {
                slot.decls
                    .iter()
                    .find(|decl| self.hierarchy.visible_in(decl, view))
                    .map(|decl| (index, *decl))
            })
            .collect();
        self.pick_overload(candidates, args, ctx_decl, ctx_owner)
    }
}

fn same_implementation(left: &Implementation, right: &Implementation) -> bool {
    match (left, right) {
        (Implementation::Concrete(left_decl), Implementation::Concrete(right_decl))
        | (Implementation::Abstract(left_decl), Implementation::Abstract(right_decl)) => {
            ptr::eq(*left_decl, *right_decl)
        }
        (Implementation::Missing, Implementation::Missing) => true,
        _ => false,
    }
}

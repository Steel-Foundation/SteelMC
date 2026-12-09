//! Selects Java overloads by arity, argument compatibility, and specificity.

use std::ptr;

use tree_sitter::Node;

use crate::model::{MethodDecl, Param, TypeDecl};

use super::Resolver;
use super::inference::ArgType;
use super::primitives::{boxed, is_primitive, unboxed, widens};

#[derive(PartialEq, Eq)]
enum Compat {
    Exact,
    Applicable,
    No,
}

impl Resolver<'_> {
    /// Java-style overload selection over `(key, declaration)` candidates.
    pub(super) fn pick_overload<K: Copy>(
        &self,
        candidates: Vec<(K, &'static MethodDecl)>,
        args: &[Node<'static>],
        ctx_decl: &MethodDecl,
        ctx_owner: &'static TypeDecl,
    ) -> Result<K, Vec<K>> {
        let by_arity: Vec<(K, &'static MethodDecl)> = candidates
            .into_iter()
            .filter(|(_, decl)| arity_matches(&decl.params, args.len()))
            .collect();
        if let [(key, _)] = by_arity.as_slice() {
            return Ok(*key);
        }
        if by_arity.is_empty() {
            return Err(Vec::new());
        }

        let arg_types: Vec<Option<ArgType>> = args
            .iter()
            .map(|arg| self.infer(*arg, ctx_decl, ctx_owner))
            .collect();
        let scored: Vec<(K, &'static MethodDecl, bool)> = by_arity
            .iter()
            .filter_map(|(key, decl)| {
                let mut exact = true;
                for (index, arg) in arg_types.iter().enumerate() {
                    let param = param_for(&decl.params, index)?;
                    match self.compat(arg.as_ref(), param) {
                        Compat::No => return None,
                        Compat::Applicable => exact = false,
                        Compat::Exact => {}
                    }
                }
                Some((*key, *decl, exact))
            })
            .collect();
        // Java prefers non-varargs applicability (phases 1-2 before 3).
        let fixed: Vec<_> = scored
            .iter()
            .filter(|(_, decl, _)| !decl.params.last().is_some_and(|param| param.varargs))
            .collect();
        let pool: Vec<_> = if fixed.is_empty() {
            scored.iter().collect()
        } else {
            fixed
        };
        if let [(key, _, _)] = pool.as_slice() {
            return Ok(*key);
        }
        let exact: Vec<_> = pool.iter().filter(|(_, _, is_exact)| *is_exact).collect();
        if let [(key, _, _)] = exact.as_slice() {
            return Ok(*key);
        }
        let most_specific: Vec<_> = pool
            .iter()
            .filter(|(_, candidate, _)| {
                pool.iter().all(|(_, other, _)| {
                    ptr::eq(*candidate, *other) || self.more_specific(candidate, other)
                })
            })
            .collect();
        if let [(key, _, _)] = most_specific.as_slice() {
            return Ok(*key);
        }
        Err(pool.iter().map(|(key, _, _)| *key).collect())
    }

    fn more_specific(&self, candidate: &'static MethodDecl, other: &'static MethodDecl) -> bool {
        candidate
            .params
            .iter()
            .zip(&other.params)
            .all(|(candidate_param, other_param)| {
                let arg = ArgType {
                    erased: candidate_param.ty.clone(),
                    written: candidate_param.raw_ty.clone(),
                    ctx: self.hierarchy.type_decl(&candidate.owner),
                };
                self.compat(Some(&arg), other_param) != Compat::No
            })
    }

    fn compat(&self, arg: Option<&ArgType>, param: &Param) -> Compat {
        let Some(arg) = arg else {
            return Compat::Applicable;
        };
        let param_type = param.ty.as_str();
        let arg_type = arg.erased.as_str();
        if param_type == "*" || param_type.starts_with('*') {
            return Compat::Applicable;
        }
        if arg_type == param_type {
            return Compat::Exact;
        }
        if arg_type == "null" {
            return if is_primitive(param_type) {
                Compat::No
            } else {
                Compat::Applicable
            };
        }
        match (is_primitive(arg_type), is_primitive(param_type)) {
            (true, true) => {
                if widens(arg_type, param_type) {
                    Compat::Applicable
                } else {
                    Compat::No
                }
            }
            (true, false) => {
                if boxed(arg_type) == Some(param_type)
                    || matches!(
                        param_type,
                        "Object" | "Number" | "Comparable" | "Serializable"
                    )
                {
                    Compat::Applicable
                } else {
                    Compat::No
                }
            }
            (false, true) => match unboxed(arg_type) {
                Some(prim) if prim == param_type || widens(prim, param_type) => Compat::Applicable,
                _ => Compat::No,
            },
            (false, false) => {
                if arg_type.ends_with("[]") != param_type.ends_with("[]") {
                    return if param_type == "Object" {
                        Compat::Applicable
                    } else {
                        Compat::No
                    };
                }
                let Some(resolved) = arg
                    .ctx
                    .and_then(|ctx| self.source.resolve_type(ctx, &arg.written))
                else {
                    return Compat::Applicable;
                };
                if self
                    .source
                    .ancestry(resolved)
                    .names
                    .contains(param_type.trim_end_matches("[]"))
                {
                    Compat::Applicable
                } else {
                    Compat::No
                }
            }
        }
    }
}

const fn arity_matches(params: &[Param], args: usize) -> bool {
    match params.last() {
        Some(last) if last.varargs => args + 1 >= params.len(),
        _ => params.len() == args,
    }
}

fn param_for(params: &[Param], index: usize) -> Option<&Param> {
    match params.last() {
        Some(last) if last.varargs && index + 1 >= params.len() => Some(last),
        _ => params.get(index),
    }
}

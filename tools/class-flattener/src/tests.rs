//! Resolution rules checked against small Java fixtures. Each case is one
//! where a naive name lookup gives a different answer than javac.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{env, fs, process, ptr};

use crate::calls::{CallOutcome, CtorOutcome, Resolver, collect_calls};
use crate::hierarchy::{Hierarchy, Implementation};
use crate::model::MethodDecl;
use crate::source::SourceTree;

struct Fixture {
    root: PathBuf,
    source: SourceTree,
}

impl Fixture {
    fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = env::temp_dir().join(format!(
            "class-flattener-test-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for (path, contents) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("fixture paths have a parent"))
                .expect("create fixture dir");
            fs::write(path, contents).expect("write fixture");
        }
        let source = SourceTree::new(root.clone()).expect("fixture root exists");
        Self { root, source }
    }

    fn hierarchy(&self, class: &str) -> Hierarchy {
        Hierarchy::build(
            &self.source,
            self.source.find_class(class).expect("class exists"),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn method(hierarchy: &Hierarchy, owner: &str, name: &str) -> &'static MethodDecl {
    hierarchy
        .type_decl(owner)
        .and_then(|ty| ty.methods.iter().find(|method| method.name == name))
        .unwrap_or_else(|| panic!("{owner}.{name} exists"))
}

/// Outcomes of calls named `callee` inside `owner.name`.
fn outcomes(
    hierarchy: &Hierarchy,
    source: &SourceTree,
    owner: &str,
    name: &str,
    callee: &str,
) -> Vec<CallOutcome> {
    let decl = method(hierarchy, owner, name);
    let resolver = Resolver { source, hierarchy };
    collect_calls(decl.file, decl.body.expect("has body"))
        .iter()
        .filter(|call| call.name == callee)
        .map(|call| resolver.resolve_call(decl, call))
        .collect()
}

fn concrete_owner(outcome: &CallOutcome) -> String {
    let implementation = match outcome {
        CallOutcome::Super(i) | CallOutcome::Dispatch(i) => i,
        CallOutcome::Direct => return "direct".to_owned(),
        CallOutcome::Ambiguous(_) => return "ambiguous".to_owned(),
        CallOutcome::Unresolved => return "unresolved".to_owned(),
    };
    match implementation {
        Implementation::Concrete(decl) => decl.owner_display.clone(),
        _ => "not concrete".to_owned(),
    }
}

#[test]
fn super_skips_classes_that_do_not_override() {
    let fixture = Fixture::new(&[
        (
            "p/A.java",
            "package p; public class A { public void tick() {} }",
        ),
        ("p/B.java", "package p; public class B extends A { }"),
        (
            "p/C.java",
            "package p; public class C extends B { public void tick() { super.tick(); } }",
        ),
    ]);
    let hierarchy = fixture.hierarchy("p.C");
    let found = outcomes(&hierarchy, &fixture.source, "p.C", "tick", "tick");
    assert_eq!(concrete_owner(&found[0]), "A");
}

#[test]
fn inherited_code_dispatches_to_the_flattened_override() {
    let fixture = Fixture::new(&[
        (
            "p/A.java",
            "package p; public class A { public void tick() { this.step(); helper(); } \
             protected void step() {} private void helper() {} }",
        ),
        (
            "p/B.java",
            "package p; public class B extends A { protected void step() {} void helper() {} }",
        ),
    ]);
    let hierarchy = fixture.hierarchy("p.B");
    assert_eq!(
        concrete_owner(&outcomes(&hierarchy, &fixture.source, "p.A", "tick", "step")[0]),
        "B"
    );
    // A private method is not overridden by a same-signature subclass method.
    assert!(matches!(
        outcomes(&hierarchy, &fixture.source, "p.A", "tick", "helper")[0],
        CallOutcome::Direct
    ));
}

#[test]
fn package_private_methods_are_not_overridden_from_another_package() {
    let fixture = Fixture::new(&[
        (
            "a/A.java",
            "package a; public class A { public void run() { hook(); } void hook() {} }",
        ),
        (
            "b/B.java",
            "package b; public class B extends a.A { void hook() {} }",
        ),
    ]);
    let hierarchy = fixture.hierarchy("b.B");
    assert!(matches!(
        outcomes(&hierarchy, &fixture.source, "a.A", "run", "hook")[0],
        CallOutcome::Direct
    ));
    assert_eq!(
        hierarchy
            .slots
            .iter()
            .filter(|slot| slot.name == "hook")
            .count(),
        2
    );
}

#[test]
fn overloads_are_chosen_by_argument_types() {
    let fixture = Fixture::new(&[
        (
            "p/A.java",
            "package p; public class A { public void put(int v) {} public void put(String v) {} \
             public void put(long v) {} public void put(byte v) {} public void put(Base v) {} public Object level() { return null; } }",
        ),
        ("p/Base.java", "package p; public class Base {}"),
        ("p/Sub.java", "package p; public class Sub extends Base {}"),
        (
            "p/B.java",
            "package p; public class B extends A { \
             public void put(String v) { super.put(1 << 1L); super.put(-(byte)1); super.put(v); } \
             public void put(Base v) { if (this.level() instanceof Sub sub && v != null) { super.put(sub); } } }",
        ),
    ]);
    let hierarchy = fixture.hierarchy("p.B");
    let target_class = hierarchy.type_decl("p.B").expect("B");
    let resolver = Resolver {
        source: &fixture.source,
        hierarchy: &hierarchy,
    };
    let params_of = |decl: &'static MethodDecl| -> Vec<String> {
        collect_calls(decl.file, decl.body.expect("body"))
            .iter()
            .filter(|call| call.name == "put")
            .map(|call| match resolver.resolve_call(decl, call) {
                CallOutcome::Super(Implementation::Concrete(target)) => target.signature(),
                _ => "unresolved".to_owned(),
            })
            .collect()
    };
    assert_eq!(
        params_of(&target_class.methods[0]),
        ["put(int)", "put(int)", "put(String)"]
    );
    // `sub` is a pattern variable declared in the condition, used in the body.
    assert_eq!(params_of(&target_class.methods[1]), ["put(Base)"]);
}

#[test]
fn class_methods_beat_defaults_and_the_most_specific_default_wins() {
    let fixture = Fixture::new(&[
        (
            "p/I.java",
            "package p; public interface I { default void a() {} default void b() {} }",
        ),
        (
            "p/J.java",
            "package p; public interface J extends I { default void b() {} }",
        ),
        (
            "p/A.java",
            "package p; public class A { public void a() {} }",
        ),
        (
            "p/B.java",
            "package p; public class B extends A implements J { \
             public void call() { a(); b(); I.super.b(); } }",
        ),
    ]);
    let hierarchy = fixture.hierarchy("p.B");
    let effective = |name: &str| {
        let slot = hierarchy
            .slots
            .iter()
            .find(|slot| slot.name == name)
            .expect("slot");
        hierarchy
            .effective(slot)
            .concrete()
            .map(|decl| decl.owner_display.clone())
    };
    assert_eq!(effective("a").as_deref(), Some("A"));
    assert_eq!(effective("b").as_deref(), Some("J"));
}

#[test]
fn qualified_interface_super_targets_that_interface() {
    let fixture = Fixture::new(&[
        (
            "p/I.java",
            "package p; public interface I { default void b() {} }",
        ),
        (
            "p/A.java",
            "package p; public class A { public void b() {} }",
        ),
        (
            "p/B.java",
            "package p; public class B extends A implements I { public void b() { I.super.b(); } }",
        ),
    ]);
    let hierarchy = fixture.hierarchy("p.B");
    assert_eq!(
        concrete_owner(&outcomes(&hierarchy, &fixture.source, "p.B", "b", "b")[0]),
        "I"
    );
}

#[test]
fn constructor_chains_follow_this_and_implicit_super() {
    let fixture = Fixture::new(&[
        (
            "p/A.java",
            "package p; public class A { public A() {} public A(int x) {} }",
        ),
        (
            "p/B.java",
            "package p; public class B extends A { public B() { this(\"x\"); } public B(String s) { } }",
        ),
    ]);
    let hierarchy = fixture.hierarchy("p.B");
    let resolver = Resolver {
        source: &fixture.source,
        hierarchy: &hierarchy,
    };
    let target_class = hierarchy.type_decl("p.B").expect("B");
    let first = resolver
        .resolve_constructor_call(&target_class.constructors[0])
        .expect("explicit this");
    assert!(!first.is_super);
    assert!(
        matches!(first.outcome, CtorOutcome::Resolved(target) if ptr::eq(target, &raw const target_class.constructors[1]))
    );
    let second = resolver
        .resolve_constructor_call(&target_class.constructors[1])
        .expect("implicit super");
    assert!(second.node.is_none());
    assert!(matches!(second.outcome, CtorOutcome::Resolved(target) if target.params.is_empty()));
}

#[test]
fn abstract_overrides_hide_inherited_bodies() {
    let fixture = Fixture::new(&[
        ("p/I.java", "package p; interface I { default void a() {} }"),
        ("p/J.java", "package p; interface J extends I { void a(); }"),
        ("p/A.java", "package p; class A { public void b() {} }"),
        (
            "p/B.java",
            "package p; abstract class B extends A implements J { public abstract void b(); }",
        ),
    ]);
    let hierarchy = fixture.hierarchy("p.B");
    for slot in &hierarchy.slots {
        assert!(matches!(
            hierarchy.effective(slot),
            Implementation::Abstract(_)
        ));
    }
}

#[test]
fn entity_calls_include_nested_classes() {
    let fixture = Fixture::new(&[
        (
            "p/Entity.java",
            "package p; class Entity { void move() {} }",
        ),
        (
            "p/A.java",
            "package p; class A { class B { void tick(Entity e) { e.move(); } } }",
        ),
    ]);
    let ty = fixture.source.find_class("p.A").expect("fixture class");
    let mut out = String::new();
    crate::entity_calls(&fixture.source, ty, &mut out);
    assert!(out.contains("A.B\ttick(Entity)\tEntity\tmove"), "{out}");
}

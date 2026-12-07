//! Java primitive conversions and numeric promotion used in call resolution.

pub(super) fn is_primitive(ty: &str) -> bool {
    matches!(
        ty,
        "boolean" | "byte" | "short" | "char" | "int" | "long" | "float" | "double"
    )
}

pub(super) fn widens(from: &str, to: &str) -> bool {
    let targets: &[&str] = match from {
        "byte" => &["short", "int", "long", "float", "double"],
        "short" | "char" => &["int", "long", "float", "double"],
        "int" => &["long", "float", "double"],
        "long" => &["float", "double"],
        "float" => &["double"],
        _ => &[],
    };
    targets.contains(&to)
}

pub(super) fn boxed(primitive: &str) -> Option<&'static str> {
    Some(match primitive {
        "boolean" => "Boolean",
        "byte" => "Byte",
        "short" => "Short",
        "char" => "Character",
        "int" => "Integer",
        "long" => "Long",
        "float" => "Float",
        "double" => "Double",
        _ => return None,
    })
}

pub(super) fn unboxed(reference: &str) -> Option<&'static str> {
    Some(match reference {
        "Boolean" => "boolean",
        "Byte" => "byte",
        "Short" => "short",
        "Character" => "char",
        "Integer" => "int",
        "Long" => "long",
        "Float" => "float",
        "Double" => "double",
        _ => return None,
    })
}

pub(super) fn unary_numeric_type(ty: &str) -> Option<&'static str> {
    promote(unboxed(ty).unwrap_or(ty), "int")
}

pub(super) fn promote(left: &str, right: &str) -> Option<&'static str> {
    const ORDER: [&str; 4] = ["int", "long", "float", "double"];
    let rank = |ty: &str| match ty {
        "byte" | "short" | "char" | "int" => Some(0),
        "long" => Some(1),
        "float" => Some(2),
        "double" => Some(3),
        _ => None,
    };
    Some(ORDER[rank(left)?.max(rank(right)?)])
}

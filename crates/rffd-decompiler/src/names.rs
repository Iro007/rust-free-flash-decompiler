use crate::{Result, Type};
use rffd_core::abc::{Multiname, Pool};
use std::fmt::Write;

/// Stable, reversible spelling. Reserve the escape prefix too, so an existing
/// identifier cannot collide with an encoded keyword or confusable name.
pub fn identifier(name: &str) -> String {
    let valid = !name.is_empty()
        && !name.starts_with("__rffd_")
        && !name.as_bytes()[0].is_ascii_digit()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'));
    let reserved = matches!(
        name,
        "as" | "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "implements"
            | "import"
            | "in"
            | "instanceof"
            | "interface"
            | "internal"
            | "is"
            | "native"
            | "new"
            | "null"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "return"
            | "static"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "use"
            | "var"
            | "void"
            | "while"
            | "with"
            | "abstract"
            | "enum"
            | "export"
            | "goto"
            | "synchronized"
            | "throws"
            | "transient"
            | "volatile"
    );
    if valid && !reserved {
        return name.to_owned();
    }
    let mut result = String::from("__rffd_");
    for byte in name.bytes() {
        let _ = write!(result, "{byte:02x}");
    }
    result
}

pub(crate) fn package(ns: &str) -> String {
    if ns.is_empty() {
        return String::new();
    }
    ns.split('.').map(identifier).collect::<Vec<_>>().join(".")
}

pub fn type_name(pool: &Pool<'_>, index: u32) -> Result<Type> {
    if index == 0 {
        return Ok(Type::Any);
    }
    let mut text = String::new();
    append_type(pool, index, &mut text, 0)?;
    Ok(Type::parse(&text))
}

fn append_type(pool: &Pool<'_>, index: u32, text: &mut String, depth: usize) -> Result<()> {
    if depth > 16 || text.len() > 4096 {
        return Err(crate::DecompileError::Limit("type expansion"));
    }
    if let Multiname::Generic { base, params } = pool.multiname(index)? {
        append_type(pool, *base, text, depth + 1)?;
        text.push_str(".<");
        for (i, &param) in params.iter().enumerate() {
            if i != 0 {
                text.push_str(", ");
            }
            append_type(pool, param, text, depth + 1)?;
        }
        text.push('>');
    } else {
        let (ns, local) = pool.parts(index)?;
        if !ns.is_empty()
            && ns != "__AS3__.vec"
            && matches!(pool.namespace_kind(index), Some(0x16 | 0x17))
        {
            text.push_str(&package(ns));
            text.push('.');
        }
        if matches!(local, "void" | "*") {
            text.push_str(local);
        } else {
            text.push_str(&identifier(local));
        }
    }
    Ok(())
}

pub(crate) fn quoted(text: &str) -> String {
    let mut result = String::with_capacity(text.len() + 2);
    result.push('"');
    for c in text.chars() {
        match c {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            c if c.is_control()
                || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
            {
                let _ = write!(result, "\\u{:04x}", c as u32);
            }
            other => result.push(other),
        }
    }
    result.push('"');
    result
}

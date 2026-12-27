mod common;

use common::{abc, lift};
use rffd_core::{Script, Vm, abc::Exception};
use rffd_decompiler::{ActionScript, Decompiler, Limits, Result, SourceOptions, identifier};
use std::time::Duration;

fn script(vm: Vm, data: &[u8]) -> Script<'_> {
    Script {
        vm,
        version: 10,
        tag_index: 0,
        stem: "movie".into(),
        trigger: None,
        data,
    }
}

fn source(code: &[u8]) -> Result<String> {
    Ok(ActionScript::default().decompile(&lift(code)?)?.source)
}

#[test]
fn joins_loops_and_switches_use_structured_syntax() -> Result<()> {
    let text = source(&[0xd1, 0x12, 6, 0, 0, 0x24, 1, 0x10, 2, 0, 0, 0x24, 2, 0x48])?;
    assert!(text.contains("n ? 1 : 2"), "{text}");
    let text = source(&[
        0x24, 0, 0xd6, 0xd2, 0xd1, 0x18, 6, 0, 0, 0xc2, 2, 0x10, 0xf4, 0xff, 0xff, 0xd2, 0x48,
    ])?;
    assert!(
        text.contains("while (") && text.contains("return local2;"),
        "{text}"
    );
    let text = source(&[
        0xd1, 0x1b, 17, 0, 0, 1, 11, 0, 0, 14, 0, 0, 0x24, 10, 0x48, 0x24, 20, 0x48, 0x24, 30, 0x48,
    ])?;
    for part in ["switch (n)", "case 0:", "case 1:", "default:", "return 30;"] {
        assert!(text.contains(part), "{text}");
    }
    Ok(())
}

#[test]
fn switch_falls_through_to_the_next_arm_without_dispatch() -> Result<()> {
    let text = source(&[
        0x24, 0, 0xd6, 0xd1, 0x1b, 19, 0, 0, 1, 11, 0, 0, 13, 0, 0, 0xc2, 2, 0xc2, 2, 0x10, 2, 0,
        0, 0xc3, 2, 0xd2, 0x48,
    ])?;
    let first_arm = text
        .split_once("case 0:")
        .and_then(|(_, rest)| rest.split_once("case 1:"));
    assert!(
        first_arm.is_some_and(|(arm, _)| arm.contains("local2") && !arm.contains("break;")),
        "{text}"
    );
    assert!(!text.contains("__rffd_pc"), "{text}");
    Ok(())
}

#[test]
fn increment_converts_dynamic_strings_before_adding() -> Result<()> {
    let actions = [0x96, 3, 0, 0, b'4', 0, 0x50, 0x26, 0];
    let script = script(Vm::Avm1, &actions);
    let result = SourceOptions::default().decompile(&script);
    assert_eq!(result.files[0].source, "trace(Number(\"4\") + 1);\n");
    assert_eq!(source(&[0x2c, 3, 0x91, 0x48])?, "return +\"n\" + 1;\n");
    assert_eq!(
        source(&[0x2c, 3, 0xc0, 0x48])?,
        "return int(int(\"n\") + 1);\n"
    );
    assert_eq!(source(&[0xd1, 0x91, 0x48])?, "return n + 1;\n");
    let mut ir = lift(&[0xd1, 0x91, 0x48])?;
    for i in &mut ir.cfg.blocks[0].instructions {
        if let rffd_decompiler::IrInstruction::Local {
            register: 1,
            ty,
            name,
            ..
        } = i
        {
            *name = "Number".into();
            *ty = rffd_decompiler::Type::Any;
        }
    }
    assert_eq!(
        ActionScript::default().decompile(&ir)?.source,
        "return +Number + 1;\n"
    );
    Ok(())
}

#[test]
fn precedence_postfix_and_enumeration() -> Result<()> {
    let text = source(&[0xd1, 0x24, 2, 0xa0, 0x24, 3, 0xa2, 0x48])?;
    assert_eq!(text, "return (n + 2) * 3;\n");
    let text = source(&[0xd1, 0x2a, 0xc0, 0xd5, 0x48])?;
    assert!(
        text.contains(" = n;\nn = int(n + 1);\nreturn __rffd_tmp"),
        "{text}"
    );
    let text = source(&[
        0x24, 0, 0xd6, 0x32, 1, 2, 0x12, 8, 0, 0, 0xd1, 0xd2, 0x23, 0x29, 0x10, 0xf1, 255, 255,
        0x47,
    ])?;
    assert!(
        text.contains("for each (") && !text.contains("__hasNext"),
        "{text}"
    );
    Ok(())
}

#[test]
fn switch_break_to_nonterminating_loop_exit_is_not_a_case_break() -> Result<()> {
    // while (n) { switch (n) { case 1: break outer; } if (n) return 1; }
    // for (;;) {}
    let text = source(&[
        0xd1, 0x12, 21, 0, 0, 0xd1, 0x1b, 11, 0, 0, 1, 11, 0, 0, 20, 0, 0, 0xd1, 0x11, 8, 0, 0,
        0x10, 0xe6, 255, 255, 0x10, 0xfc, 255, 255, 0x24, 1, 0x48,
    ])?;
    assert!(
        text.contains("break __rffd_loop") && text.contains("return 1;"),
        "{text}"
    );
    Ok(())
}

#[test]
fn switch_arms_rejoin_inside_enumeration() -> Result<()> {
    let text = source(&[
        0x24, 0, 0xd6, 0x32, 1, 2, 0x12, 26, 0, 0, 0xd1, 0xd2, 0x23, 0x73, 0x1b, 15, 0, 0, 0, 8, 0,
        0, 0x24, 1, 0xd7, 0x10, 3, 0, 0, 0x24, 2, 0xd7, 0x10, 0xdf, 255, 255, 0x47,
    ])?;
    for part in ["for each (", "switch (", "case 0:", "default:", "break;"] {
        assert!(text.contains(part), "{text}");
    }
    Ok(())
}

#[test]
fn returning_catch_leaves_normal_return_outside_try() {
    let data = abc(
        &[0xd1, 0x66, 5, 0x29, 0x24, 42, 0x48, 0x29, 0x24, 255, 0x48],
        &[Exception {
            from: 0,
            to: 4,
            target: 7,
            ty: 6,
            name: 7,
        }],
    );
    let report = SourceOptions::default().decompile(&script(Vm::Avm2, &data));
    assert_eq!(report.errors, 0, "{report:?}");
    let text = &report.files[0].source;
    let (_, catch) = text.split_once("catch (failure:Error)").unwrap_or_default();
    let (handler, continuation) = catch.split_once('}').unwrap_or_default();
    assert!(
        handler.contains("return -1;") && continuation.contains("return 42;"),
        "{text}"
    );
}

#[test]
fn method_signature_catch_and_limits_are_local() {
    let data = abc(
        &[0xd1, 3, 0x29, 0x24, 0, 0x48],
        &[Exception {
            from: 0,
            to: 2,
            target: 2,
            ty: 6,
            name: 7,
        }],
    );
    let input = script(Vm::Avm2, &data);
    let report = SourceOptions::default().decompile(&input);
    assert_eq!(report.errors, 0, "{report:?}");
    let text = &report.files[0].source;
    assert!(
        text.contains("function method_0(n:int):int") && text.contains("catch (failure:Error)"),
        "{text}"
    );
    assert!(text.contains("throw \"Unreachable try exit\";"), "{text}");
    let report = SourceOptions {
        limits: Limits {
            timeout: Duration::ZERO,
            ..Limits::default()
        },
        ..SourceOptions::default()
    }
    .decompile(&input);
    assert!(report.errors > 0 && report.files[0].source.contains("[rffd-error]"));
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.method == Some(0) && d.message.contains("timeout"))
    );
}

#[test]
fn avm1_nested_fault_preserves_outer_trace_and_sibling_function() {
    let bytes = [
        0x9b, 6, 0, b'f', 0, 0, 0, 2, 0, 0x17, 0, 0x9b, 6, 0, b'g', 0, 0, 0, 7, 0, 0x96, 3, 0, 0,
        b'x', 0, 0x3e, 0x96, 3, 0, 0, b'y', 0, 0x26, 0,
    ];
    let mut input = script(Vm::Avm1, &bytes);
    input.trigger = Some("press\nunsafe".into());
    let report = SourceOptions::default().decompile(&input);
    assert_eq!((report.methods, report.errors), (3, 1), "{report:?}");
    let text = &report.files[0].source;
    for part in [
        "// on press unsafe",
        "function f()",
        "[rffd-error] method #1",
        "function g()",
        "return \"x\";",
        "trace(\"y\");",
    ] {
        assert!(text.contains(part), "{text}");
    }
}

#[test]
fn bad_abc_is_reported_and_identifiers_cannot_inject_source() {
    let report = SourceOptions::default().decompile(&script(Vm::Avm2, b"broken"));
    assert!(report.errors > 0 && report.files[0].source.contains("[rffd-error]"));
    let bad = [
        "",
        "9",
        "class",
        "a/b",
        "clаss",
        "a\u{202e}b",
        "__rffd_63",
        "};\nthrow x",
    ];
    let names = bad.map(identifier);
    assert!(
        names
            .iter()
            .all(|s| s.starts_with("__rffd_") && s.is_ascii() && !s.contains('/'))
    );
    assert_eq!(
        names.iter().collect::<std::collections::HashSet<_>>().len(),
        names.len()
    );
}

#[test]
fn class_recovery_preserves_siblings_after_bad_bytecode() {
    let mut data = vec![16, 0, 46, 0, 0, 0, 0, 6];
    for name in ["Sample", "Object", "bad", "answer", "int"] {
        data.push(name.len() as u8);
        data.extend_from_slice(name.as_bytes());
    }
    data.extend([2, 0x16, 0, 0, 6]);
    for i in 1..=5 {
        data.extend([7, 1, i]);
    }
    data.push(5);
    for result in [0, 0, 5, 5, 0] {
        data.extend([0, result, 0, 0]);
    }
    data.extend([
        0, 1, 1, 2, 1, 0, 0, 2, // sealed class, instance initializer and two traits
        3, 1, 0, 2, 4, 1, 0, 3, // bad() and answer()
        1, 0, 1, 4, 1, 1, 4, 0, 0, // static initializer and script
        5,
    ]);
    for (method, body) in [
        &[0xd0, 0x49, 0, 0x47][..],
        &[0x47],
        &[0xff],
        &[0x24, 42, 0x48],
        &[0x47],
    ]
    .iter()
    .enumerate()
    {
        data.extend([method as u8, 2, 1, 0, 1, body.len() as u8]);
        data.extend_from_slice(body);
        data.extend([0, 0]);
    }
    let report = SourceOptions::default().decompile(&script(Vm::Avm2, &data));
    assert_eq!(
        (report.methods, report.errors, report.files.len()),
        (5, 1, 1),
        "{report:?}"
    );
    let file = &report.files[0];
    assert_eq!(file.name, "Sample");
    for part in [
        "public class Sample",
        "public function Sample()",
        "[rffd-error] method #2",
        "public function answer():int",
        "return 42;",
    ] {
        assert!(file.source.contains(part), "{file:?}");
    }
}

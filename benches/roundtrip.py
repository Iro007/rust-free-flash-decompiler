#!/usr/bin/env python3
"""Rebuild and run only trusted AS3 sources and freshly generated test classes."""

import argparse
import hashlib
import json
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def run(*cmd):
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    # ASC can exit with status zero even after reporting a compiler error.
    if p.returncode or "[Compiler] Error" in p.stderr + p.stdout:
        detail = "\n".join(line for line in (p.stderr + p.stdout).splitlines()
                           if "Picked up " not in line)
        raise RuntimeError(detail.strip()[-1500:])
    return p.stdout


def compile_as(tools, source, imported=None, swf=False):
    cmd = ["java", "-jar", tools.asc, "-AS3", "-import", tools.builtin]
    if imported:
        cmd.extend(["-import", imported])
    else:
        cmd.extend(["-strict", "-md"])
    if swf:
        cmd.extend(["-swf", f"fixture.{source.stem},100,100"])
    run(*cmd, source)
    abc = source.with_suffix(".abc")
    if not abc.is_file():
        raise RuntimeError("ASC did not produce ABC")
    return abc


def evaluate(tools, name, work):
    work.mkdir()
    source = Path(shutil.copy(ROOT / "sources" / f"{name}.as", work))
    check = Path(shutil.copy(ROOT / "sources" / f"{name}Check.as", work))
    original = compile_as(tools, source, swf=True)
    movie = source.with_suffix(".swf")
    if tools.corpus:
        tools.corpus.mkdir(exist_ok=True, parents=True)
        shutil.copy(movie, tools.corpus / f"source_{name}.swf")
    return compare(tools, work, movie, original, check, [source.name])


def generated(tools, root):
    # Never run a SWF supplied via --corpus. Use a fresh temporary directory.
    corpus = root / "generated"
    run(tools.generator, corpus)
    for filename, spec in json.loads((corpus / "inventory.json").read_text()).items():
        if "abc" not in spec:
            continue
        movie = corpus / filename
        work = root / movie.stem
        work.mkdir()
        tag, methods = spec["abc"]
        original = work / "input.abc"
        run(tools.rffd, "dump", movie, "--tag", str(tag), "-o", original)
        classes = [f"BenchClass{i}" for i in range(spec["units"])]
        check = work / "check.as"
        check.write_text("import bench.*;\n" + "".join(
            f"print(new {cls}().compute{method}());\n"
            for cls in classes for method in range(methods)
        ))
        yield compare(tools, work, movie, original, check, [f"{cls}.as" for cls in classes])


def compare(tools, work, movie, original, check, units):
    driver = compile_as(tools, check, original)
    expected = run(tools.avmshell, original, driver)
    if not expected.strip():
        raise RuntimeError("Empty reference trace")
    commands = {"rffd": [tools.rffd, "decompile", movie, "--json", "-o", work / "rffd"]}
    if tools.deobfuscate:
        commands["rffd-clean"] = [
            tools.rffd, "decompile", movie, "--deobfuscate", "--json", "-o", work / "rffd-clean"
        ]
    if tools.ffdec_jar:
        commands["jpexs"] = [
            "java", "-jar", tools.ffdec_jar, "-config", "autoDeobfuscate=false",
            "-export", "script", work / "jpexs", movie
        ]
        if tools.deobfuscate:
            commands["jpexs-clean"] = [
                "java", "-jar", tools.ffdec_jar, "-config", "autoDeobfuscate=true",
                "-export", "script", work / "jpexs-clean", movie
            ]
    result = {
        "name": movie.stem, "units": len(units), "trace_lines": len(expected.splitlines()),
        "trace_sha256": hashlib.sha256(expected.encode()).hexdigest(),
    }
    for engine, command in commands.items():
        row = result[engine] = {"recompiled": False, "match": False}
        try:
            output = run(*command)
            if engine.startswith("rffd"):
                row.update(json.loads(output))
            recovered = sorted((work / engine).rglob("*.as"), key=lambda p: p.name)
            if [p.name for p in recovered] != sorted(units):
                raise RuntimeError(f"Expected {len(units)} named units, got {len(recovered)}")
            text = "\n".join(p.read_text(encoding="utf-8-sig") for p in recovered)
            row["source_bytes"] = len(text.encode())
            row["nonempty_lines"] = sum(bool(line.strip()) for line in text.splitlines())
            source = recovered[0]
            if len(units) > 1:
                source = work / engine / "combined.as"
                source.write_text(text)
            rebuilt = compile_as(tools, source)
            row["recompiled"] = True
            observed = run(tools.avmshell, rebuilt, driver)
            row["match"] = expected == observed
            if not row["match"]:
                row["observed_sha256"] = hashlib.sha256(observed.encode()).hexdigest()
                row["first_difference"] = next(
                    (i for i, (a, b) in enumerate(zip(expected.splitlines(), observed.splitlines()), 1)
                     if a != b), min(len(expected.splitlines()), len(observed.splitlines())) + 1)
        except (RuntimeError, subprocess.TimeoutExpired) as exc:
            row["failure"] = str(exc).replace(str(work), "<fixture>")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--asc", required=True, type=Path)
    parser.add_argument("--builtin", required=True, type=Path)
    parser.add_argument("--avmshell", required=True, type=Path)
    parser.add_argument("--ffdec-jar", type=Path)
    parser.add_argument("--rffd", type=Path, default=ROOT.parent / "target/release/rffd")
    parser.add_argument("--generator", type=Path, help="Trusted gen_corpus binary for class tests")
    parser.add_argument("--corpus", type=Path, help="Also save the original compiled fixtures")
    parser.add_argument("--json", type=Path)
    parser.add_argument("--deobfuscate", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        names = sorted(p.stem[:-5] for p in (ROOT / "sources").glob("*Check.as"))
        if not names:
            parser.error("No fixtures")
        rows = [evaluate(args, name, Path(temp) / name) for name in names]
        if args.generator:
            rows.extend(generated(args, Path(temp)))
    report = json.dumps(rows, indent=2) + "\n"
    print(report, end="")
    if args.json:
        args.json.write_text(report)
    return int(any(
        not entry["match"] or entry.get("errors", 0)
        for row in rows for key, entry in row.items() if key.startswith("rffd")
    ))


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3
"""Recompile and execute only the small, trusted AS3 fixtures in sources/."""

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


def compile_as(tools, source, imported=None):
    cmd = ["java", "-jar", tools.asc, "-AS3", "-import", tools.builtin]
    if imported:
        cmd.extend(["-import", imported])
    else:
        cmd.extend(["-strict", "-md", "-swf", f"fixture.{source.stem},100,100"])
    run(*cmd, source)
    abc = source.with_suffix(".abc")
    if not abc.is_file():
        raise RuntimeError("ASC did not produce ABC")
    return abc


def evaluate(tools, name, work):
    work.mkdir()
    source = Path(shutil.copy(ROOT / "sources" / f"{name}.as", work))
    check = Path(shutil.copy(ROOT / "sources" / f"{name}Check.as", work))
    original = compile_as(tools, source)
    driver = compile_as(tools, check, original)
    expected = run(tools.avmshell, original, driver)
    if not expected.strip():
        raise RuntimeError("Empty reference trace")
    movie = source.with_suffix(".swf")
    if tools.corpus:
        tools.corpus.mkdir(exist_ok=True, parents=True)
        shutil.copy(movie, tools.corpus / f"source_{name}.swf")
    commands = {"rffd": [tools.rffd, "decompile", movie, "--json", "-o", work / "rffd"]}
    if tools.deobfuscate:
        commands["rffd-clean"] = [
            tools.rffd, "decompile", movie, "--deobfuscate", "--json", "-o", work / "rffd-clean"
        ]
    if tools.ffdec_jar:
        commands["jpexs"] = [
            "java", "-jar", tools.ffdec_jar, "-export", "script", work / "jpexs", movie
        ]
    result = {
        "name": name, "trace_lines": len(expected.splitlines()),
        "trace_sha256": hashlib.sha256(expected.encode()).hexdigest(),
    }
    for engine, command in commands.items():
        row = result[engine] = {"recompiled": False, "match": False}
        try:
            output = run(*command)
            if engine.startswith("rffd"):
                row.update(json.loads(output))
            recovered = list((work / engine).rglob(source.name))
            if len(recovered) != 1:
                raise RuntimeError(f"Expected one {source.name}, got {len(recovered)}")
            text = recovered[0].read_text()
            row["source_bytes"] = len(text.encode())
            row["nonempty_lines"] = sum(bool(line.strip()) for line in text.splitlines())
            rebuilt = compile_as(tools, recovered[0])
            row["recompiled"] = True
            observed = run(tools.avmshell, rebuilt, driver)
            row["match"] = expected == observed
            if not row["match"]:
                row["observed_sha256"] = hashlib.sha256(observed.encode()).hexdigest()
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
    parser.add_argument("--corpus", type=Path, help="Also save the original compiled fixtures")
    parser.add_argument("--json", type=Path)
    parser.add_argument("--deobfuscate", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        names = sorted(p.stem[:-5] for p in (ROOT / "sources").glob("*Check.as"))
        if not names:
            parser.error("No fixtures")
        rows = [evaluate(args, name, Path(temp) / name) for name in names]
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

#!/usr/bin/env python3
"""Recompile and play only the generated AVM1 timelines and trusted AS2 source."""

import argparse
import hashlib
import json
import os
import re
import selectors
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from roundtrip import ROOT, run


def trace(player, movie, work):
    command = [player, "--no-gui", "--graphics", "gl", "--frame-rate", "120",
               "--storage", "memory", "--config", work / "config", "--tcp-connections", "deny",
               "--filesystem-access-mode", "deny", "--open-url-mode", "deny", movie]
    env = {**os.environ, "RUST_LOG": "avm_trace=info", "NO_COLOR": "1"}
    deadline = time.monotonic() + 15
    with selectors.DefaultSelector() as sel, subprocess.Popen(
            command, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as proc:
        sel.register(proc.stdout, selectors.EVENT_READ)
        output = bytearray()
        try:
            while len(output) < 1 << 20 and sel.select(deadline - time.monotonic()):
                chunk = os.read(proc.stdout.fileno(), 4096)
                if not chunk:
                    break
                output.extend(chunk)
                if b"avm_trace: rffd:done\n" in output:
                    values = re.findall(rb"avm_trace: (.*)\n", output)
                    return values[:values.index(b"rffd:done")]
            raise RuntimeError("No final trace from player")
        finally:
            proc.kill()


def import_scripts(tools, blank, scripts, movie):
    run("java", "-jar", tools.ffdec_jar, "-onerror", "abort", "-importScript",
        blank, movie, scripts)
    if not movie.is_file():
        raise RuntimeError("No movie produced by script import")


def timeline(tools, movie, work, frames, source=None):
    work.mkdir()
    tags = json.loads(run(tools.rffd, "tags", movie, "--json"))
    actions = [t["index"] for t in tags if t["code"] == 12]
    if len(actions) != frames:
        raise RuntimeError("Expected one DoAction per frame")
    # Never re-import into the original: a skipped import could silently pass.
    empty = work / "empty.bin"
    empty.write_bytes(b"\0")
    blank = work / "blank.swf"
    replacements = [arg for i in actions for arg in ("--replace", f"{i}={empty}")]
    run(tools.rffd, "edit", movie, "-o", blank, *replacements)
    if source:
        scripts = work / "original"
        (scripts / "frame_1").mkdir(parents=True)
        shutil.copy(source, scripts / "frame_1" / "DoAction.as")
        movie = work / "original.swf"
        import_scripts(tools, blank, scripts, movie)
    expected = trace(tools.ruffle, movie, work)
    if len(expected) < frames:
        raise RuntimeError("Incomplete reference trace")
    result = {"name": work.name, "frames": frames, "trace_lines": len(expected),
              "trace_sha256": hashlib.sha256(b"\n".join(expected)).hexdigest()}
    for engine in ("rffd", "jpexs", "rffd-clean", "jpexs-clean"):
        row = result[engine] = {"recompiled": False, "match": False}
        folder = work / engine
        scripts = folder / "scripts"
        clean = engine.endswith("-clean")
        try:
            if engine.startswith("rffd"):
                args = ["--deobfuscate"] if clean else []
                row.update(json.loads(run(tools.rffd, "decompile", movie, "--json",
                                          "-o", folder, *args)))
                for frame, index in enumerate(actions, 1):
                    src = folder / f"avm1_doaction_tag{index}" / "0" / f"doaction_tag{index}.as"
                    dest = scripts / f"frame_{frame}"
                    dest.mkdir(parents=True)
                    shutil.copy(src, dest / "DoAction.as")
            else:
                run("java", "-jar", tools.ffdec_jar, "-config", f"autoDeobfuscate={int(clean)}",
                    "-export", "script", folder, movie)
            units = list(scripts.glob("frame_*/DoAction.as"))
            if len(units) != frames:
                raise RuntimeError("Missing frame scripts")
            row["source_bytes"] = sum(f.stat().st_size for f in units)
            rebuilt = folder / "rebuilt.swf"
            import_scripts(tools, blank, scripts, rebuilt)
            row["recompiled"] = True
            observed = trace(tools.ruffle, rebuilt, folder)
            row["match"] = observed == expected
            if not row["match"]:
                row["observed_sha256"] = hashlib.sha256(b"\n".join(observed)).hexdigest()
        except (RuntimeError, OSError, subprocess.TimeoutExpired) as exc:
            row["failure"] = str(exc).replace(str(work), "<fixture>")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rffd", type=Path, default=ROOT.parent / "target/release/rffd")
    parser.add_argument("--generator", type=Path, default=ROOT.parent / "target/release/gen_corpus")
    parser.add_argument("--ffdec-jar", type=Path, required=True)
    parser.add_argument("--ruffle", type=Path, required=True)
    parser.add_argument("--json", type=Path)
    tools = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        corpus = root / "corpus"
        run(tools.generator, corpus)
        rows = []
        for name, spec in json.loads((corpus / "inventory.json").read_text()).items():
            if not spec.get("timeline"):
                continue
            movie = corpus / name
            rows.append(timeline(tools, movie, root / movie.stem, spec["scripts"]))
            if spec["scripts"] == 1:
                rows.append(timeline(tools, movie, root / "Legacy", 1, ROOT / "sources/Legacy.as"))
    report = json.dumps(rows, indent=2) + "\n"
    print(report, end="")
    if tools.json:
        tools.json.write_text(report)
    return int(not rows or any(not row[k]["match"] or row[k]["errors"]
                               for row in rows for k in ("rffd", "rffd-clean")))


if __name__ == "__main__":
    raise SystemExit(main())

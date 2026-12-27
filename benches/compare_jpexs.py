#!/usr/bin/env python3
"""Reproducible head-to-head benchmark harness: rffd (Rust) vs JPEXS ffdec (Java).

Uses Python 3 standard library only.
Measures median wall-clock time (ms), peak RSS memory (MB), extracted file count,
and error/crash count across a deterministic SWF corpus.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import re
import resource
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any


MAX_RSS_RE = re.compile(r"Maximum resident set size \(kbytes\):\s*(\d+)")


def detect_cpu_model() -> str:
    cpuinfo = Path("/proc/cpuinfo")
    if cpuinfo.exists():
        for line in cpuinfo.read_text(errors="ignore").splitlines():
            if line.lower().startswith("model name"):
                _, _, val = line.partition(":")
                return val.strip()
    return platform.processor() or platform.machine()


def detect_total_ram_gb() -> float | None:
    meminfo = Path("/proc/meminfo")
    if meminfo.exists():
        for line in meminfo.read_text(errors="ignore").splitlines():
            if line.startswith("MemTotal:"):
                parts = line.split()
                if len(parts) >= 2 and parts[1].isdigit():
                    return round(int(parts[1]) / (1024 * 1024), 1)
    return None


def get_cmd_version(cmd: list[str]) -> str:
    try:
        proc = subprocess.run(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=15,
            check=False,
        )
        for line in proc.stdout.splitlines():
            line = line.strip()
            if line and not line.startswith("NOTE: Picked up"):
                return line
    except Exception:
        pass
    return "unknown"


def run_measured(cmd: list[str], use_gnu_time: bool) -> dict[str, Any]:
    """Execute command and measure wall-clock ms and peak RSS MB."""
    actual_cmd = ["/usr/bin/time", "-v", *cmd] if use_gnu_time else cmd
    t0 = time.perf_counter()
    proc = subprocess.run(
        actual_cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    elapsed_ms = (time.perf_counter() - t0) * 1000.0

    peak_rss_kb = 0
    if use_gnu_time:
        match = MAX_RSS_RE.search(proc.stderr)
        if match:
            peak_rss_kb = int(match.group(1))
    else:
        ru = resource.getrusage(resource.RUSAGE_CHILDREN)
        peak_rss_kb = int(ru.ru_maxrss)

    return {
        "returncode": proc.returncode,
        "elapsed_ms": elapsed_ms,
        "peak_rss_mb": peak_rss_kb / 1024.0,
        "stderr_tail": proc.stderr[-400:] if proc.returncode != 0 else "",
    }


def count_files(directory: Path) -> int:
    if not directory.exists():
        return 0
    return sum(1 for p in directory.rglob("*") if p.is_file())


def benchmark_export(
    tool_name: str,
    build_cmd: Any,
    swf_path: Path,
    runs: int,
    use_gnu_time: bool,
) -> dict[str, Any]:
    times: list[float] = []
    rss_values: list[float] = []
    extracted_counts: list[int] = []
    errors = 0

    for _ in range(runs):
        with tempfile.TemporaryDirectory(prefix=f"bench_{tool_name}_") as tmp:
            out_dir = Path(tmp) / "out"
            out_dir.mkdir(parents=True, exist_ok=True)
            cmd = build_cmd(swf_path, out_dir)
            res = run_measured(cmd, use_gnu_time)
            times.append(res["elapsed_ms"])
            rss_values.append(res["peak_rss_mb"])
            extracted_counts.append(count_files(out_dir))
            if res["returncode"] != 0:
                errors += 1

    return {
        "median_ms": round(statistics.median(times), 2),
        "min_ms": round(min(times), 2),
        "max_ms": round(max(times), 2),
        "peak_rss_mb": round(statistics.median(rss_values), 2),
        "extracted_files": int(statistics.median(extracted_counts)),
        "errors": errors,
    }


def benchmark_inspect(
    build_cmd: Any,
    swf_path: Path,
    runs: int,
    use_gnu_time: bool,
) -> dict[str, Any]:
    times: list[float] = []
    rss_values: list[float] = []
    errors = 0

    for _ in range(runs):
        cmd = build_cmd(swf_path)
        res = run_measured(cmd, use_gnu_time)
        times.append(res["elapsed_ms"])
        rss_values.append(res["peak_rss_mb"])
        if res["returncode"] != 0:
            errors += 1

    return {
        "median_ms": round(statistics.median(times), 2),
        "peak_rss_mb": round(statistics.median(rss_values), 2),
        "errors": errors,
    }


def format_markdown(payload: dict[str, Any]) -> str:
    env = payload["environment"]
    has_jpexs = env["jpexs_available"]
    runs = env["runs_per_fixture"]

    lines: list[str] = [
        "# Benchmarks: `rffd` (Rust) vs JPEXS `ffdec` (Java)",
        "",
        "Reproducible head-to-head benchmarks comparing **Rust Free Flash Decompiler (`rffd`)** against **JPEXS Free Flash Decompiler (`ffdec`)** on the exact same deterministic SWF corpus.",
        "",
        "## Test Environment",
        "",
        "| Property | Value |",
        "| --- | --- |",
        f"| OS / Kernel | `{env['os']}` |",
        f"| CPU | `{env['cpu']}` ({env['cpu_cores']} logical cores) |",
        f"| RAM | `{env['ram_gb']} GB` |" if env["ram_gb"] else "| RAM | `unknown` |",
        f"| Rust / `rffd` | `{env['rustc']}` (`rffd {env['rffd_version']}`, release build) |",
        f"| Java / JPEXS | `{env['java']}` / `{env['jpexs_version']}` |"
        if has_jpexs
        else "| Java / JPEXS | `pending local run` (not detected in benchmark environment) |",
        f"| Runs per fixture | Median of {runs} runs; peak RSS via `{env['rss_method']}` |",
        "",
        "## Full Asset + Script Export (`images, shapes, sounds, binary, scripts`)",
        "",
        "- `rffd` command: `rffd export <file.swf> -o <out> --types images,shapes,sounds,binary,scripts`",
        "- JPEXS command: `java -jar ffdec.jar -export image,shape,sound,binaryData,script <out> <file.swf>`",
        "",
    ]

    if has_jpexs:
        lines.extend(
            [
                "| Fixture | Size | `rffd` Time | JPEXS Time | Speedup | `rffd` Peak RSS | JPEXS Peak RSS | Memory Ratio | `rffd` Files (Errs) | JPEXS Files (Errs) |",
                "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
            ]
        )
        for row in payload["fixtures"]:
            r = row["export"]["rffd"]
            j = row["export"]["jpexs"]
            speedup = j["median_ms"] / r["median_ms"] if r["median_ms"] > 0 else 0.0
            mem_ratio = j["peak_rss_mb"] / r["peak_rss_mb"] if r["peak_rss_mb"] > 0 else 0.0
            size_str = format_size(row["size_bytes"])
            lines.append(
                f"| `{row['name']}` | {size_str} | **{r['median_ms']:.2f} ms** | {j['median_ms']:.2f} ms | **{speedup:.1f}x** | **{r['peak_rss_mb']:.2f} MB** | {j['peak_rss_mb']:.2f} MB | **{mem_ratio:.1f}x** | {r['extracted_files']} ({r['errors']}) | {j['extracted_files']} ({j['errors']}) |"
            )
    else:
        lines.extend(
            [
                "| Fixture | Size | `rffd` Time | JPEXS Time | `rffd` Peak RSS | JPEXS Peak RSS | `rffd` Files (Errs) |",
                "| --- | ---: | ---: | ---: | ---: | ---: | ---: |",
            ]
        )
        for row in payload["fixtures"]:
            r = row["export"]["rffd"]
            size_str = format_size(row["size_bytes"])
            lines.append(
                f"| `{row['name']}` | {size_str} | **{r['median_ms']:.2f} ms** | pending local run | **{r['peak_rss_mb']:.2f} MB** | pending local run | {r['extracted_files']} ({r['errors']}) |"
            )

    lines.extend(
        [
            "",
            "## Header & Tag Inspection (`rffd info` vs `ffdec -dumpSWF`)",
            "",
        ]
    )
    if has_jpexs:
        lines.extend(
            [
                "| Fixture | Size | `rffd info` Time | JPEXS `-dumpSWF` Time | Speedup | `rffd` Peak RSS | JPEXS Peak RSS | Memory Ratio |",
                "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
            ]
        )
        for row in payload["fixtures"]:
            r = row["inspect"]["rffd"]
            j = row["inspect"]["jpexs"]
            speedup = j["median_ms"] / r["median_ms"] if r["median_ms"] > 0 else 0.0
            mem_ratio = j["peak_rss_mb"] / r["peak_rss_mb"] if r["peak_rss_mb"] > 0 else 0.0
            size_str = format_size(row["size_bytes"])
            lines.append(
                f"| `{row['name']}` | {size_str} | **{r['median_ms']:.2f} ms** | {j['median_ms']:.2f} ms | **{speedup:.1f}x** | **{r['peak_rss_mb']:.2f} MB** | {j['peak_rss_mb']:.2f} MB | **{mem_ratio:.1f}x** |"
            )
    else:
        lines.extend(
            [
                "| Fixture | Size | `rffd info` Time | JPEXS `-dumpSWF` Time | `rffd` Peak RSS | JPEXS Peak RSS |",
                "| --- | ---: | ---: | ---: | ---: | ---: |",
            ]
        )
        for row in payload["fixtures"]:
            r = row["inspect"]["rffd"]
            size_str = format_size(row["size_bytes"])
            lines.append(
                f"| `{row['name']}` | {size_str} | **{r['median_ms']:.2f} ms** | pending local run | **{r['peak_rss_mb']:.2f} MB** | pending local run |"
            )

    lines.extend(
        [
            "",
            "## Notes on Methodology",
            "",
            "- Both tools are invoked as cold CLI processes on every run, matching real-world CLI / batch-decompilation workflows.",
            "- `rffd` (Phase 1) exports P-code disassembly for scripts, whereas JPEXS exports decompiled ActionScript source; Phase 2 will add full structured ActionScript decompilation to `rffd` and benchmark both P-code and full decompilation side by side.",
            "- Peak RSS is measured externally via `/usr/bin/time -v` (`Maximum resident set size`) so both Rust native allocations and JVM heap + metaspace + GC overhead are captured identically.",
            "",
            "## Reproduce Locally",
            "",
            "```bash",
            "cargo build --release --workspace",
            "./target/release/gen_corpus benches/corpus",
            "python3 benches/compare_jpexs.py --corpus benches/corpus --ffdec-jar /path/to/ffdec.jar --runs 3",
            "```",
            "",
        ]
    )
    return "\n".join(lines)


def format_size(n: int) -> str:
    if n >= 1024 * 1024:
        return f"{n / (1024 * 1024):.2f} MB"
    if n >= 1024:
        return f"{n / 1024:.1f} KB"
    return f"{n} B"


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Head-to-head benchmark harness: rffd vs JPEXS ffdec"
    )
    parser.add_argument(
        "--corpus",
        type=Path,
        default=Path("benches/corpus"),
        help="Directory containing .swf benchmark fixtures",
    )
    parser.add_argument(
        "--rffd",
        type=Path,
        default=Path("target/release/rffd"),
        help="Path to compiled rffd release binary",
    )
    parser.add_argument(
        "--ffdec-jar",
        type=Path,
        default=None,
        help="Path to JPEXS ffdec.jar (optional; auto-checks FFDEC_JAR env var)",
    )
    parser.add_argument("--runs", type=int, default=3, help="Runs per fixture (median)")
    parser.add_argument(
        "--json-out",
        type=Path,
        default=Path("benches/results.json"),
        help="Output JSON results path",
    )
    parser.add_argument(
        "--md-out",
        type=Path,
        default=Path("BENCHMARKS.md"),
        help="Output Markdown summary path",
    )
    args = parser.parse_args()

    if not args.rffd.exists():
        print(f"error: rffd binary not found at {args.rffd}; run `cargo build --release`", file=sys.stderr)
        return 1

    swf_files = sorted(args.corpus.glob("*.swf"))
    if not swf_files:
        print(f"error: no .swf fixtures found in {args.corpus}; run `./target/release/gen_corpus {args.corpus}`", file=sys.stderr)
        return 1

    ffdec_jar = args.ffdec_jar
    if ffdec_jar is None and os.environ.get("FFDEC_JAR"):
        ffdec_jar = Path(os.environ["FFDEC_JAR"])
    java_bin = shutil.which("java")
    jpexs_available = bool(java_bin and ffdec_jar and ffdec_jar.exists())
    use_gnu_time = Path("/usr/bin/time").exists()

    jpexs_version = "unavailable"
    if jpexs_available and ffdec_jar is not None:
        proc = subprocess.run(
            ["java", "-jar", str(ffdec_jar), "-dumpSWF", str(swf_files[0])],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            check=False,
        )
        m = re.search(r"JPEXS Free Flash Decompiler v\.?([0-9.]+)", proc.stdout)
        if m:
            jpexs_version = f"JPEXS FFDec {m.group(1)}"
        else:
            # Fallback: check CHANGELOG.md next to ffdec.jar
            changelog = ffdec_jar.parent / "CHANGELOG.md"
            if changelog.exists():
                cm = re.search(r"##\s*([0-9]+\.[0-9]+\.[0-9]+)", changelog.read_text(errors="ignore"))
                jpexs_version = f"JPEXS FFDec {cm.group(1)}" if cm else ffdec_jar.name
            else:
                jpexs_version = ffdec_jar.name

    rffd_ver = get_cmd_version([str(args.rffd), "--version"]).replace("rffd ", "")

    fixtures_out: list[dict[str, Any]] = []
    for swf in swf_files:
        print(f"Benchmarking {swf.name} ({format_size(swf.stat().st_size)})...")

        rffd_export = benchmark_export(
            "rffd",
            lambda p, out: [
                str(args.rffd),
                "export",
                str(p),
                "-o",
                str(out),
                "--types",
                "images,shapes,sounds,binary,scripts",
            ],
            swf,
            args.runs,
            use_gnu_time,
        )
        rffd_inspect = benchmark_inspect(
            lambda p: [str(args.rffd), "info", str(p)],
            swf,
            args.runs,
            use_gnu_time,
        )

        export_entry: dict[str, Any] = {"rffd": rffd_export}
        inspect_entry: dict[str, Any] = {"rffd": rffd_inspect}

        if jpexs_available and ffdec_jar is not None:
            jpexs_export = benchmark_export(
                "jpexs",
                lambda p, out, jar=ffdec_jar: [
                    "java",
                    "-jar",
                    str(jar),
                    "-export",
                    "image,shape,sound,binaryData,script",
                    str(out),
                    str(p),
                ],
                swf,
                args.runs,
                use_gnu_time,
            )
            jpexs_inspect = benchmark_inspect(
                lambda p, jar=ffdec_jar: [
                    "java",
                    "-jar",
                    str(jar),
                    "-dumpSWF",
                    str(p),
                ],
                swf,
                args.runs,
                use_gnu_time,
            )
            export_entry["jpexs"] = jpexs_export
            inspect_entry["jpexs"] = jpexs_inspect

        fixtures_out.append(
            {
                "name": swf.name,
                "size_bytes": swf.stat().st_size,
                "export": export_entry,
                "inspect": inspect_entry,
            }
        )

    payload: dict[str, Any] = {
        "environment": {
            "os": f"{platform.system()} {platform.release()} ({platform.machine()})",
            "cpu": detect_cpu_model(),
            "cpu_cores": os.cpu_count() or 1,
            "ram_gb": detect_total_ram_gb(),
            "rustc": get_cmd_version(["rustc", "--version"]),
            "rffd_version": rffd_ver,
            "java": get_cmd_version(["java", "-version"]) if java_bin else "not installed",
            "jpexs_version": jpexs_version,
            "jpexs_available": jpexs_available,
            "runs_per_fixture": args.runs,
            "rss_method": "/usr/bin/time -v" if use_gnu_time else "resource.getrusage",
        },
        "fixtures": fixtures_out,
    }

    args.json_out.parent.mkdir(parents=True, exist_ok=True)
    args.json_out.write_text(json.dumps(payload, indent=2) + "\n")
    args.md_out.write_text(format_markdown(payload))
    print(f"Wrote {args.json_out} and {args.md_out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

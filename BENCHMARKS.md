# Benchmarks: `rffd` (Rust) vs JPEXS `ffdec` (Java)

Reproducible head-to-head benchmarks comparing **Rust Free Flash Decompiler (`rffd`)** against **JPEXS Free Flash Decompiler (`ffdec`)** on the exact same deterministic SWF corpus.

## Test Environment

| Property | Value |
| --- | --- |
| OS / Kernel | `Linux 6.8.0-1060-aws (x86_64)` |
| CPU | `Intel(R) Xeon(R) Processor` (8 logical cores) |
| RAM | `31.3 GB` |
| Rust / `rffd` | `rustc 1.100.0 (0ef1bc386 2026-11-09)` (`rffd 0.1.0`, release build) |
| Java / JPEXS | `openjdk version "17.0.21.1" 2026-11-17` / `ffdec.jar` |
| Runs per fixture | Median of 3 runs; peak RSS via `/usr/bin/time -v` |

## Full Asset + Script Export (`images, shapes, sounds, binary, scripts`)

- `rffd` command: `rffd export <file.swf> -o <out> --types images,shapes,sounds,binary,scripts`
- JPEXS command: `java -jar ffdec.jar -export image,shape,sound,binaryData,script <out> <file.swf>`

| Fixture | Size | `rffd` Time | JPEXS Time | Speedup | `rffd` Peak RSS | JPEXS Peak RSS | Memory Ratio | `rffd` Files (Errs) | JPEXS Files (Errs) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `01_small_avm1.swf` | 238 B | **3.00 ms** | 587.18 ms | **195.7x** | **2.88 MB** | 125.44 MB | **43.6x** | 4 (0) | 4 (0) |
| `02_medium_avm2.swf` | 1.2 KB | **4.00 ms** | 1127.28 ms | **281.8x** | **3.25 MB** | 339.41 MB | **104.4x** | 2 (0) | 26 (0) |
| `03_large_multi_asset.swf` | 13.80 MB | **10.37 ms** | 1505.21 ms | **145.2x** | **19.50 MB** | 453.34 MB | **23.2x** | 253 (0) | 263 (0) |
| `04_nested_packed.swf` | 565 B | **2.82 ms** | 1017.98 ms | **361.0x** | **2.88 MB** | 289.70 MB | **100.6x** | 3 (0) | 5 (0) |

## Header & Tag Inspection (`rffd info` vs `ffdec -dumpSWF`)

| Fixture | Size | `rffd info` Time | JPEXS `-dumpSWF` Time | Speedup | `rffd` Peak RSS | JPEXS Peak RSS | Memory Ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `01_small_avm1.swf` | 238 B | **2.17 ms** | 465.49 ms | **214.5x** | **2.88 MB** | 103.54 MB | **36.0x** |
| `02_medium_avm2.swf` | 1.2 KB | **2.40 ms** | 551.94 ms | **230.0x** | **3.00 MB** | 121.35 MB | **40.4x** |
| `03_large_multi_asset.swf` | 13.80 MB | **14.03 ms** | 686.43 ms | **48.9x** | **16.62 MB** | 166.38 MB | **10.0x** |
| `04_nested_packed.swf` | 565 B | **2.30 ms** | 498.24 ms | **216.6x** | **2.88 MB** | 120.72 MB | **41.9x** |

## Notes on Methodology

- Both tools are invoked as cold CLI processes on every run, matching real-world CLI / batch-decompilation workflows.
- `rffd` (Phase 1) exports P-code disassembly for scripts, whereas JPEXS exports decompiled ActionScript source; Phase 2 will add full structured ActionScript decompilation to `rffd` and benchmark both P-code and full decompilation side by side.
- Peak RSS is measured externally via `/usr/bin/time -v` (`Maximum resident set size`) so both Rust native allocations and JVM heap + metaspace + GC overhead are captured identically.

## Reproduce Locally

```bash
cargo build --release --workspace
./target/release/gen_corpus benches/corpus
python3 benches/compare_jpexs.py --corpus benches/corpus --ffdec-jar /path/to/ffdec.jar --runs 3
```

# Rust Free Flash Decompiler (`rffd`)

High-performance, low-memory Flash SWF analyzer, parallel asset extractor, AVM1/AVM2 disassembler, and unpacker written in Rust — engineered to surpass JPEXS Free Flash Decompiler (`ffdec`) in speed, peak memory footprint, fault isolation, and encrypted/packed SWF handling.

## Architecture

| Crate | Role |
| --- | --- |
| `crates/rffd-core` | Zero-copy `memmap2` lazy SWF index (`FWS`/`CWS`/`ZWS`), on-demand `decode_tag`, `rayon` parallel extractor (images, SVG shapes, sounds, font metadata, binary blobs, scripts), and fault-isolated AVM2 (ABC) + AVM1 P-code disassemblers |
| `crates/rffd-decompiler` | IR / CFG / SSA trait interfaces (`CfgBuilder`, `MethodIr`, `DecompileResult`) ready for Phase 2 structured ActionScript decompilation |
| `crates/rffd-deobf` | Modular fixed-point deobfuscation pipeline (`DeobfPass`, `DeobfPipeline`) ready for Phase 3 |
| `crates/rffd-unpack` | `UnpackerPlugin` trait + static nested SWF detection (`FWS`/`CWS`/`ZWS` magic scan inside `DefineBinaryData`) |
| `crates/rffd-cli` | Fast `clap` CLI (`rffd info`, `rffd export`, `rffd disasm`, `rffd bench`) |

## Build & Test

Requires Rust stable (Edition 2024, `rustc >= 1.85`):

```bash
cargo build --release --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

The compiled CLI binary is located at `target/release/rffd`.

## CLI Usage

```bash
# Inspect header, tag histogram, AVM1/AVM2 presence, nested SWFs, and peak RSS
rffd info game.swf
rffd info game.swf --json

# Parallel asset extraction (images, shapes->SVG, sounds, fonts, binary, scripts)
rffd export game.swf -o ./out
rffd export game.swf -o ./out --types images,shapes,sounds,binary,scripts

# Disassemble AVM2 (AS3/ABC) and/or AVM1 (AS1/2) P-code with per-method fault isolation
rffd disasm game.swf
rffd disasm game.swf -o ./pcode --avm2

# Self-benchmark JSON timing + peak RSS on a file or directory
rffd bench ./benches/corpus --runs 3
```

## Benchmark Summary (`rffd` vs JPEXS `ffdec` 26.6.0)

Measured on Linux x86_64 (8-core Intel Xeon, OpenJDK 17, `rustc 1.100.0`, median of 3 cold runs, peak RSS via `/usr/bin/time -v`). Full methodology, inspection benchmarks, and reproduction steps are in [BENCHMARKS.md](BENCHMARKS.md).

| Fixture | Size | `rffd` Export | JPEXS Export | Speedup | `rffd` Peak RSS | JPEXS Peak RSS | Memory Ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `01_small_avm1.swf` | 238 B | **3.00 ms** | 587.18 ms | **195.7x** | **2.88 MB** | 125.44 MB | **43.6x** |
| `02_medium_avm2.swf` | 1.2 KB | **4.00 ms** | 1127.28 ms | **281.8x** | **3.25 MB** | 339.41 MB | **104.4x** |
| `03_large_multi_asset.swf` | 13.80 MB | **10.37 ms** | 1505.21 ms | **145.2x** | **19.50 MB** | 453.34 MB | **23.2x** |
| `04_nested_packed.swf` | 565 B | **2.82 ms** | 1017.98 ms | **361.0x** | **2.88 MB** | 289.70 MB | **100.6x** |

Reproduce locally:

```bash
cargo build --release --workspace
./target/release/gen_corpus benches/corpus
python3 benches/compare_jpexs.py --corpus benches/corpus --ffdec-jar /path/to/ffdec.jar --runs 3
```

## Roadmap

See [ROADMAP.md](ROADMAP.md) for the full 6-phase plan (Phase 0 & Phase 1 completed; Phase 2 IR/CFG/SSA decompiler next).

## License

Dual-licensed under MIT OR Apache-2.0.

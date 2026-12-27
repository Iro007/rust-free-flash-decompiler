# Roadmap — Rust Free Flash Decompiler (`rffd`)

`rffd` is engineered in six incremental phases, each backed by reproducible benchmarks against JPEXS Free Flash Decompiler (`ffdec`).

---

## Phase 0 — Reproducible Benchmark Harness (`rffd` vs JPEXS `ffdec`) [Completed]

- Deterministic SWF corpus generator (`benches/gen_corpus.rs`) producing real AVM1, AVM2, >10 MB multi-asset, and nested/packed SWF fixtures.
- Stdlib-only Python benchmark harness (`benches/compare_jpexs.py`) measuring median wall-clock latency, external peak RSS (`/usr/bin/time -v`), extracted asset counts, and fault/crash counts.
- Published baseline numbers in `BENCHMARKS.md` and structured JSON in `benches/results.json`.

## Phase 1 — Low-Memory Lazy Core & Parallel Extractor [Completed]

- `rffd-core`: zero-copy `memmap2`-backed `SwfIndex` supporting `FWS` (uncompressed), `CWS` (zlib), and `ZWS` (LZMA) with lazy tag offset indexing and on-demand `decode_tag(index)`.
- Parallel asset extraction (`rayon`) for images (JPEG/PNG/GIF + `DefineBitsLossless`/`2` -> PNG), vector shapes (`DefineShape` v1–v4 -> standalone SVG), sounds (MP3/ADPCM/WAV PCM), font metadata (JSON), `DefineBinaryData`, and scripts.
- Full P-code disassemblers for **AVM2 (ABC)** and **AVM1 (AS1/2)** with strict per-method fault isolation and zero `unwrap()` panics on untrusted input.
- `rffd-unpack`: `UnpackerPlugin` trait + static nested SWF detection (`FWS`/`CWS`/`ZWS`) inside `DefineBinaryData`.
- `rffd-cli`: `rffd info`, `rffd export`, `rffd disasm`, and `rffd bench` subcommands.

## Phase 2 — Formal IR / CFG / SSA Decompiler for AVM2 & AVM1 [Next]

- Lift AVM2 and AVM1 P-code into typed stackless IR and build full Control-Flow Graphs (`CfgBuilder`) with dominance frontiers and SSA construction (`MethodIr`).
- Structural control-flow recovery (`if`/`else`, `while`, `for`, `switch`, `try`/`catch`/`finally`, short-circuit boolean expressions, closures, E4X).
- Type inference from ABC traits, coercions, and method signatures.
- Clean ActionScript 3 and ActionScript 1/2 source emitter (`Decompiler` trait) with round-trip readability benchmarks against JPEXS.

## Phase 3 — Modular Deobfuscation Passes

- Fixed-point `DeobfPipeline` operating on SSA IR (`rffd-deobf`):
  - Dead-code and opaque-predicate elimination.
  - Control-flow unflattening (state-machine dispatchers & bogus switch traps).
  - Constant folding, string decryption/inlining, and arithmetic simplification.
  - Identifier renaming for illegal/confusable Unicode and keyword-shadowed symbols.
- Per-method timeout and fault-isolation guards so adversarial obfuscators never hang or crash a batch job.

## Phase 4 — Static + Dynamic Ruffle Unpacker for Encrypted SWFs

- Expand `rffd-unpack` with static signature unpackers for common Flash protectors, loaders, and XOR/RC4/AES binary-data wrappers.
- Optional headless dynamic unpacking via an embedded Ruffle runtime hook: intercept `Loader.loadBytes` / `MovieClip.loadMovie` in a sandboxed VM and dump decrypted child SWFs automatically.
- Recursive multi-stage unpacking with provenance manifest output.

## Phase 5 — Surgical Incremental Editing & Lightweight Native UI

- Byte-exact surgical tag patching (`SwfEditor`): replace individual scripts, images, shapes, or binary blobs without re-encoding untouched tags.
- Optional lightweight native desktop UI (`egui` / `iced`) backed by the same lazy `SwfIndex` so inspecting 100+ MB SWFs uses a fraction of the RAM required by Swing-based tools.

use clap::{Parser, Subcommand, ValueEnum};
use rffd_core::{
    AssetFilter, CompressionKind, Replacement, SwfEditor, SwfIndex, Vm, extract_assets, peak_rss_kb,
};
use rffd_decompiler::{Limits, SourceOptions};
use rffd_deobf::DeobfPipeline;
use rffd_unpack::{UnpackLimits, extract_bundle, extract_nested, scan_nested_swfs};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "rffd",
    version,
    about = "Rust Free Flash Decompiler — high-performance, low-memory SWF analyzer, extractor, and disassembler"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// List the zero-based top-level tag indices used by dump and edit.
    Tags {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Write one original item in replacement format, or a raw read-only tag payload.
    Dump {
        file: PathBuf,
        #[arg(long)]
        tag: usize,
        /// Extract only the AVM2 code bytes of a method.
        #[arg(long)]
        method: Option<usize>,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Apply replacements in order and save a verified new movie.
    Edit {
        file: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        /// TAG=FILE or TAG:METHOD=FILE. Repeat for multiple changes.
        #[arg(long, value_name = "PATCH")]
        replace: Vec<String>,
        /// Preserve the source codec by default.
        #[arg(long, value_enum, ignore_case = true)]
        compression: Option<Codec>,
        /// Explicitly upgrade the SWF version (may change player behavior).
        #[arg(long)]
        swf_version: Option<u8>,
    },
    /// Inspect SWF header, tag histogram, AVM1/AVM2 presence, nested SWFs, and peak RSS.
    Info {
        /// Path to the input SWF file.
        file: PathBuf,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Extract assets in parallel using rayon.
    Export {
        /// Path to the input SWF file.
        file: PathBuf,
        /// Output directory.
        #[arg(short = 'o', long = "output")]
        output: PathBuf,
        /// Comma-separated asset types: images,shapes,sounds,fonts,binary,scripts (default: all).
        #[arg(long = "types", default_value = "all")]
        types: String,
    },
    /// Disassemble AVM2 (ABC) and/or AVM1 bytecode to P-code with per-method fault isolation.
    Disasm {
        /// Path to the input SWF file.
        file: PathBuf,
        /// Optional output directory (prints to stdout if omitted).
        #[arg(short = 'o', long = "output")]
        output: Option<PathBuf>,
        /// Include only AVM1 (AS1/2) scripts.
        #[arg(long)]
        avm1: bool,
        /// Include only AVM2 (AS3/ABC) scripts.
        #[arg(long)]
        avm2: bool,
    },
    /// Recover ActionScript source, isolating malformed methods as annotated stubs.
    Decompile {
        file: PathBuf,
        /// Write one .as file per source unit; otherwise print source.
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        avm1: bool,
        #[arg(long)]
        avm2: bool,
        /// Wall-clock budget for each method.
        #[arg(long, default_value_t = 2000)]
        timeout_ms: u64,
        /// Simplify SSA, constant branches and pure switch dispatchers.
        #[arg(long)]
        deobfuscate: bool,
        /// Emit machine-readable counts alongside exported files.
        #[arg(long, requires = "output")]
        json: bool,
    },
    /// Validate and extract nested movies without executing ActionScript.
    Unpack {
        file: PathBuf,
        /// Scan a binary bundle or unencrypted ZIP instead of SWF tags.
        #[arg(long)]
        bundle: bool,
        /// New or empty directory for SWFs and manifest.json.
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, default_value_t = 8)]
        max_depth: usize,
        #[arg(long, default_value_t = 1024)]
        max_movies: usize,
        /// Aggregate budget in MiB for wrappers, attempted decodes and output.
        #[arg(long, default_value_t = 256)]
        max_mib: usize,
        #[arg(long)]
        json: bool,
    },
    /// Run a self-benchmark on a single SWF file or directory of SWFs and output JSON metrics.
    Bench {
        /// Path to a single SWF file or directory containing .swf files.
        target: PathBuf,
        /// Number of timed runs per file (median reported).
        #[arg(long, default_value_t = 3)]
        runs: usize,
        /// Optional output directory to also benchmark full asset export.
        #[arg(short = 'o', long = "export-dir")]
        export_dir: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Codec {
    Fws,
    Cws,
    Zws,
}

#[derive(Serialize)]
struct InfoOutput {
    file: String,
    compression: String,
    version: u8,
    file_size_bytes: u64,
    uncompressed_length_bytes: u32,
    stage_width_px: f64,
    stage_height_px: f64,
    frame_rate: f64,
    num_frames: u16,
    avm_kind: String,
    total_tags: usize,
    tag_histogram: BTreeMap<String, usize>,
    nested_swfs: Vec<rffd_unpack::EmbeddedSwfCandidate>,
    elapsed_ms: f64,
    peak_rss_mb: f64,
}

#[derive(Serialize)]
struct BenchFileResult {
    file: String,
    file_size_bytes: u64,
    total_tags: usize,
    avm_kind: String,
    nested_swfs: usize,
    index_median_ms: f64,
    export_median_ms: Option<f64>,
    extracted_total: Option<usize>,
    errors: usize,
    peak_rss_mb: f64,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err)
            if err
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        Commands::Tags { file, json } => {
            let movie = SwfIndex::open(file)?;
            let mut out = io::BufWriter::new(io::stdout().lock());
            if json {
                serde_json::to_writer(&mut out, movie.tags())?;
                writeln!(out)?;
            } else {
                writeln!(
                    out,
                    "{:>7}  {:>5}  {:>10}  {:>10}  {:<27} Replacement",
                    "Index", "Code", "Offset", "Bytes", "Tag"
                )?;
                for tag in movie.tags() {
                    let kind = Replacement::for_code(tag.code)
                        .map(|k| format!("{k:?}"))
                        .unwrap_or_default();
                    writeln!(
                        out,
                        "{:>7}  {:>5}  {:>10}  {:>10}  {:<27} {kind}",
                        tag.index,
                        tag.code,
                        tag.header_offset,
                        tag.data_len,
                        tag.name()
                    )?;
                }
            }
            out.flush()?;
            Ok(())
        }
        Commands::Dump {
            file,
            tag,
            method,
            output,
        } => {
            let editor = SwfEditor::new(SwfIndex::open(file)?);
            let bytes = match method {
                Some(m) => std::borrow::Cow::Borrowed(editor.method_code(tag, m)?),
                None => editor.original_item(tag)?,
            };
            fs::File::create_new(output)?.write_all(&bytes)?;
            Ok(())
        }
        Commands::Edit {
            file,
            output,
            replace,
            compression,
            swf_version,
        } => {
            let mut editor = SwfEditor::new(SwfIndex::open(file)?);
            for patch in replace {
                let (at, path) = patch
                    .split_once('=')
                    .ok_or("expected TAG=FILE or TAG:METHOD=FILE")?;
                let (tag, method) = match at.split_once(':') {
                    Some((tag, method)) => (tag, Some(method.parse()?)),
                    None => (at, None),
                };
                editor.replace_file(tag.parse()?, method, Path::new(path))?;
            }
            let header = editor.movie().header();
            let compression = match compression {
                Some(Codec::Fws) => CompressionKind::None,
                Some(Codec::Cws) => CompressionKind::Zlib,
                Some(Codec::Zws) => CompressionKind::Lzma,
                None => header.compression,
            };
            editor.save_with_version(
                &output,
                compression,
                swf_version.unwrap_or(header.version),
            )?;
            writeln!(
                io::stdout().lock(),
                "Saved and verified {} ({} changed tags, {})",
                output.display(),
                editor.changes().len(),
                compression.as_magic()
            )?;
            Ok(())
        }
        Commands::Info { file, json } => cmd_info(&file, json),
        Commands::Export {
            file,
            output,
            types,
        } => cmd_export(&file, &output, &types),
        Commands::Disasm {
            file,
            output,
            avm1,
            avm2,
        } => cmd_disasm(&file, output.as_deref(), avm1, avm2),
        Commands::Decompile {
            file,
            output,
            avm1,
            avm2,
            timeout_ms,
            deobfuscate,
            json,
        } => {
            let pipeline = DeobfPipeline::default();
            let options = SourceOptions {
                limits: Limits {
                    timeout: Duration::from_millis(timeout_ms),
                    ..Limits::default()
                },
                transform: deobfuscate.then_some(&pipeline),
            };
            cmd_decompile(&file, output.as_deref(), avm1, avm2, json, options)
        }
        Commands::Unpack {
            file,
            bundle,
            output,
            max_depth,
            max_movies,
            max_mib,
            json,
        } => {
            let limits = UnpackLimits {
                max_depth,
                max_movies,
                max_total_bytes: max_mib.saturating_mul(1 << 20),
                ..UnpackLimits::default()
            };
            let report = if bundle {
                extract_bundle(&file, &output, limits)?
            } else {
                extract_nested(&SwfIndex::open(file)?, &output, limits)?
            };
            let mut out = io::stdout().lock();
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&report)?)?;
            } else {
                let count = report
                    .movies
                    .iter()
                    .filter(|m| m.duplicate_of.is_none())
                    .count();
                writeln!(
                    out,
                    "Extracted {count} unique movies ({} occurrences, {} bytes); {} issues. Manifest: {}",
                    report.movies.len(),
                    report.written_bytes,
                    report.issues.len(),
                    output.join("manifest.json").display()
                )?;
                if let Some(reason) = report.stopped {
                    writeln!(out, "Stopped at limit: {reason}")?;
                }
            }
            Ok(())
        }
        Commands::Bench {
            target,
            runs,
            export_dir,
        } => cmd_bench(&target, runs.max(1), export_dir.as_deref()),
    }
}

fn cmd_info(file: &Path, json: bool) -> Result<(), Box<dyn std::error::Error>> {
    let start = Instant::now();
    let index = SwfIndex::open(file)?;
    let nested = scan_nested_swfs(&index);
    let hist: BTreeMap<String, usize> = index
        .tag_histogram()
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let peak_rss_mb = peak_rss_kb() as f64 / 1024.0;
    let h = index.header();

    let out = InfoOutput {
        file: file.display().to_string(),
        compression: h.compression.as_magic().to_string(),
        version: h.version,
        file_size_bytes: h.file_size,
        uncompressed_length_bytes: h.uncompressed_length,
        stage_width_px: h.stage_width_px,
        stage_height_px: h.stage_height_px,
        frame_rate: h.frame_rate,
        num_frames: h.num_frames,
        avm_kind: format!("{:?}", h.avm_kind),
        total_tags: index.tags().len(),
        tag_histogram: hist,
        nested_swfs: nested,
        elapsed_ms,
        peak_rss_mb,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("File:          {}", out.file);
        println!(
            "Header:        {} v{} ({} bytes on disk, {} bytes uncompressed)",
            out.compression, out.version, out.file_size_bytes, out.uncompressed_length_bytes
        );
        println!(
            "Stage:         {:.1} x {:.1} px @ {:.2} fps ({} frames)",
            out.stage_width_px, out.stage_height_px, out.frame_rate, out.num_frames
        );
        println!("AVM:           {}", out.avm_kind);
        println!("Total Tags:    {}", out.total_tags);
        println!("Nested SWFs:   {}", out.nested_swfs.len());
        for cand in &out.nested_swfs {
            println!(
                "  - tag #{} (DefineBinaryData id={}): {} v{} @ offset 0x{:x} ({} bytes)",
                cand.tag_index,
                cand.character_id,
                cand.compression.as_magic(),
                cand.version,
                cand.offset,
                cand.available_bytes
            );
        }
        println!("Tag Histogram:");
        for (name, count) in &out.tag_histogram {
            println!("  {name:<28} {count}");
        }
        println!(
            "Performance:   {:.2} ms | peak RSS: {:.2} MB",
            out.elapsed_ms, out.peak_rss_mb
        );
    }
    Ok(())
}

fn cmd_export(file: &Path, output: &Path, types: &str) -> Result<(), Box<dyn std::error::Error>> {
    let start = Instant::now();
    let index = SwfIndex::open(file)?;
    let filter = AssetFilter::from_csv(types);
    let report = extract_assets(&index, output, filter)?;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let peak_rss_mb = peak_rss_kb() as f64 / 1024.0;

    println!(
        "Exported {} assets from {} -> {} in {:.2} ms (peak RSS: {:.2} MB)",
        report.total_extracted(),
        file.display(),
        output.display(),
        elapsed_ms,
        peak_rss_mb
    );
    println!(
        "  images={} shapes={} sounds={} fonts={} binary={} scripts={} errors={}",
        report.images,
        report.shapes,
        report.sounds,
        report.fonts,
        report.binary,
        report.scripts,
        report.errors.len()
    );
    for err in &report.errors {
        eprintln!("  [warn] {err}");
    }
    Ok(())
}

fn cmd_disasm(
    file: &Path,
    output: Option<&Path>,
    only_avm1: bool,
    only_avm2: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let include_avm1 = only_avm1 || !only_avm2;
    let include_avm2 = only_avm2 || !only_avm1;

    let index = SwfIndex::open(file)?;

    if let Some(dir) = output {
        fs::create_dir_all(dir)?;
    }

    let mut script_count = 0usize;
    let mut isolated_errors = 0usize;

    for result in index.scripts() {
        let script = match result {
            Ok(script) => script,
            Err(err) => {
                isolated_errors += 1;
                eprintln!("; [rffd-error] {err}");
                continue;
            }
        };
        let prefix = match script.vm {
            Vm::Avm1 if include_avm1 => "avm1",
            Vm::Avm2 if include_avm2 => "avm2",
            _ => continue,
        };
        let (text, errors) = script.pcode();
        script_count += 1;
        isolated_errors += errors;
        if let Some(dir) = output {
            fs::write(dir.join(format!("{prefix}_{}.pcode", script.stem)), text)?;
        } else {
            write!(io::stdout().lock(), "{text}")?;
        }
    }

    if let Some(dir) = output {
        println!(
            "Disassembled {script_count} script tag(s) -> {} (isolated faults: {isolated_errors})",
            dir.display()
        );
    }
    Ok(())
}

fn cmd_decompile(
    file: &Path,
    output: Option<&Path>,
    avm1: bool,
    avm2: bool,
    json: bool,
    options: SourceOptions<'_>,
) -> Result<(), Box<dyn std::error::Error>> {
    let index = SwfIndex::open(file)?;
    let (mut files, mut methods, mut errors, mut warnings) = (0usize, 0usize, 0usize, 0usize);
    for result in index.scripts() {
        let script = match result {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[rffd-error] {e}");
                errors += 1;
                continue;
            }
        };
        let vm = match script.vm {
            Vm::Avm1 if avm1 || !avm2 => "avm1",
            Vm::Avm2 if avm2 || !avm1 => "avm2",
            _ => continue,
        };
        let report = options.decompile(&script);
        methods += report.methods;
        errors += report.errors;
        for diagnostic in &report.diagnostics {
            let level = if diagnostic.error {
                "error"
            } else {
                warnings += 1;
                "warning"
            };
            let at = diagnostic
                .method
                .map_or_else(String::new, |i| format!(" method #{i}"));
            eprintln!("[rffd-{level}] {}{at}: {}", script.stem, diagnostic.message);
        }
        for (i, unit) in report.files.into_iter().enumerate() {
            files += 1;
            if let Some(base) = output {
                let dir = base
                    .join(format!("{vm}_{}", script.stem))
                    .join(i.to_string());
                fs::create_dir_all(&dir)?;
                let name = if unit.name.len() <= 200 {
                    unit.name
                } else {
                    format!("unit_{i}")
                };
                fs::write(dir.join(format!("{name}.as")), unit.source)?;
            } else {
                writeln!(
                    io::stdout().lock(),
                    "// {} / {}\n{}",
                    script.stem,
                    unit.name,
                    unit.source
                )?;
            }
        }
    }
    if json {
        println!(
            "{}",
            serde_json::json!({"files":files,"methods":methods,"errors":errors,"warnings":warnings})
        );
    } else if output.is_some() {
        println!(
            "Recovered {files} source units; methods={methods} errors={errors} warnings={warnings}"
        );
    }
    Ok(())
}

fn cmd_bench(
    target: &Path,
    runs: usize,
    export_dir: Option<&Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut files = Vec::new();
    if target.is_dir() {
        for entry in fs::read_dir(target)? {
            let path = entry?.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("swf"))
            {
                files.push(path);
            }
        }
        files.sort();
    } else {
        files.push(target.to_path_buf());
    }

    let mut results = Vec::with_capacity(files.len());
    for file in files {
        let mut index_times = Vec::with_capacity(runs);
        let mut last_index = None;
        for _ in 0..runs {
            let t0 = Instant::now();
            let idx = SwfIndex::open(&file)?;
            index_times.push(t0.elapsed().as_secs_f64() * 1000.0);
            last_index = Some(idx);
        }
        let Some(idx) = last_index else {
            continue;
        };
        let nested_count = scan_nested_swfs(&idx).len();

        let (export_median_ms, extracted_total, errors) = if let Some(base_out) = export_dir {
            let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("swf");
            let out_sub = base_out.join(stem);
            let mut exp_times = Vec::with_capacity(runs);
            let mut last_count = 0usize;
            let mut last_errs = 0usize;
            for _ in 0..runs {
                let t0 = Instant::now();
                let rep = extract_assets(&idx, &out_sub, AssetFilter::all())?;
                exp_times.push(t0.elapsed().as_secs_f64() * 1000.0);
                last_count = rep.total_extracted();
                last_errs = rep.errors.len();
            }
            (Some(median(&mut exp_times)), Some(last_count), last_errs)
        } else {
            (None, None, 0)
        };

        let h = idx.header();
        results.push(BenchFileResult {
            file: file.display().to_string(),
            file_size_bytes: h.file_size,
            total_tags: idx.tags().len(),
            avm_kind: format!("{:?}", h.avm_kind),
            nested_swfs: nested_count,
            index_median_ms: median(&mut index_times),
            export_median_ms,
            extracted_total,
            errors,
            peak_rss_mb: peak_rss_kb() as f64 / 1024.0,
        });
    }

    println!("{}", serde_json::to_string_pretty(&results)?);
    Ok(())
}

fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    }
}

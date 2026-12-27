use clap::{Parser, Subcommand};
use rffd_core::{
    AssetFilter, SwfIndex, disassemble_abc, disassemble_avm1, extract_assets, peak_rss_kb,
};
use rffd_unpack::scan_nested_swfs;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use swf::Tag;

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
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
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
    let swf_version = index.header().version;

    if let Some(dir) = output {
        fs::create_dir_all(dir)?;
    }

    let mut script_count = 0usize;
    let mut isolated_errors = 0usize;

    for entry in index.tags() {
        let is_avm1 = matches!(entry.code, 12 | 26 | 34 | 39 | 59 | 70);
        let is_avm2 = matches!(entry.code, 72 | 82);
        if !((include_avm1 && is_avm1) || (include_avm2 && is_avm2)) {
            continue;
        }

        let tag = match index.decode_tag(entry.index) {
            Ok(t) => t,
            Err(err) => {
                isolated_errors += 1;
                eprintln!(
                    "; [rffd-error] failed to decode tag #{} (code {}): {err}",
                    entry.index, entry.code
                );
                continue;
            }
        };

        let mut outputs: Vec<(String, String, usize)> = Vec::new();
        match tag {
            Tag::DoAbc(bytes) if include_avm2 => {
                let label = format!("avm2_doabc_tag{}", entry.index);
                let d = disassemble_abc(bytes, &label);
                outputs.push((format!("{label}.pcode"), d.to_pcode_text(), d.error_count()));
            }
            Tag::DoAbc2(abc) if include_avm2 => {
                let raw = abc.name.to_str_lossy(swf::UTF_8);
                let clean: String = raw
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .take(48)
                    .collect();
                let label = if clean.is_empty() {
                    format!("avm2_doabc2_tag{}", entry.index)
                } else {
                    format!("avm2_doabc2_tag{}_{clean}", entry.index)
                };
                let d = disassemble_abc(abc.data, &label);
                outputs.push((format!("{label}.pcode"), d.to_pcode_text(), d.error_count()));
            }
            Tag::DoAction(actions) if include_avm1 => {
                let label = format!("avm1_doaction_tag{}", entry.index);
                let d = disassemble_avm1(actions, swf_version, &label);
                outputs.push((format!("{label}.pcode"), d.to_pcode_text(), d.error_count()));
            }
            Tag::DoInitAction { id, action_data } if include_avm1 => {
                let label = format!("avm1_doinit_{id}_tag{}", entry.index);
                let d = disassemble_avm1(action_data, swf_version, &label);
                outputs.push((format!("{label}.pcode"), d.to_pcode_text(), d.error_count()));
            }
            Tag::DefineButton2(btn) if include_avm1 => {
                for (act_idx, act) in btn.actions.iter().enumerate() {
                    if act.action_data.is_empty() {
                        continue;
                    }
                    let stem = format!("avm1_button_{}_tag{}_action{act_idx}", btn.id, entry.index);
                    let trigger = rffd_core::avm1::format_button_action_trigger(act);
                    let label = format!("{stem} [on {trigger}]");
                    let d = disassemble_avm1(act.action_data, swf_version, &label);
                    outputs.push((format!("{stem}.pcode"), d.to_pcode_text(), d.error_count()));
                }
            }
            Tag::PlaceObject(po) if include_avm1 => {
                for (act_idx, act) in po
                    .clip_actions
                    .iter()
                    .flat_map(|ca| ca.records.iter())
                    .enumerate()
                {
                    if act.action_data.is_empty() {
                        continue;
                    }
                    let stem =
                        format!("avm1_clip_tag{}_depth{}_{act_idx}", entry.index, po.depth);
                    let trigger = rffd_core::avm1::format_clip_action_trigger(act);
                    let label = format!("{stem} [on {trigger}]");
                    let d = disassemble_avm1(act.action_data, swf_version, &label);
                    outputs.push((format!("{stem}.pcode"), d.to_pcode_text(), d.error_count()));
                }
            }
            Tag::DefineSprite(sprite) if include_avm1 => {
                let mut frame = 1usize;
                for (sub_idx, sub_tag) in sprite.tags.iter().enumerate() {
                    match sub_tag {
                        Tag::ShowFrame => frame += 1,
                        Tag::DoAction(actions) => {
                            let label = format!(
                                "avm1_sprite_{}_frame{frame}_tag{}_sub{sub_idx}",
                                sprite.id, entry.index
                            );
                            let d = disassemble_avm1(actions, swf_version, &label);
                            outputs.push((
                                format!("{label}.pcode"),
                                d.to_pcode_text(),
                                d.error_count(),
                            ));
                        }
                        Tag::DoInitAction { id, action_data } => {
                            let label = format!(
                                "avm1_sprite_{}_init{id}_tag{}_sub{sub_idx}",
                                sprite.id, entry.index
                            );
                            let d = disassemble_avm1(action_data, swf_version, &label);
                            outputs.push((
                                format!("{label}.pcode"),
                                d.to_pcode_text(),
                                d.error_count(),
                            ));
                        }
                        Tag::PlaceObject(po) => {
                            for (act_idx, act) in po
                                .clip_actions
                                .iter()
                                .flat_map(|ca| ca.records.iter())
                                .enumerate()
                            {
                                if act.action_data.is_empty() {
                                    continue;
                                }
                                let stem = format!(
                                    "avm1_sprite_{}_clip_tag{}_sub{sub_idx}_{act_idx}",
                                    sprite.id, entry.index
                                );
                                let trigger = rffd_core::avm1::format_clip_action_trigger(act);
                                let label = format!("{stem} [on {trigger}]");
                                let d = disassemble_avm1(act.action_data, swf_version, &label);
                                outputs.push((
                                    format!("{stem}.pcode"),
                                    d.to_pcode_text(),
                                    d.error_count(),
                                ));
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => continue,
        }

        for (filename, text, errs) in outputs {
            script_count += 1;
            isolated_errors += errs;

            if let Some(dir) = output {
                fs::write(dir.join(&filename), text)?;
            } else {
                print!("{text}");
            }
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
            let stem = file
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("swf");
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

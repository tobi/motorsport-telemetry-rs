//! Inspect, convert, and verify motorsport telemetry recordings.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "CLI: stdout is the product, stderr carries diagnostics"
)]

use motorsport_telemetry::motorsport_telemetry_core::{
    names, Diagnostic, Diagnostics, FileMetadata, Severity, SourceIdentity, TelemetrySource,
};
use motorsport_telemetry::{
    align_sources, merge_sources, open_metadata_with_options, open_with_options, verify_with,
    AlignmentReport, ChannelMergePolicy, MergeError, MergeOptions, OpenOptions, SourceExt,
    TelemetryError, TelemetryFile, TrackAuditOptions, VerifyError, VerifyKind, VerifyReport,
};
use serde_json::json;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt::Write;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use telemetry_format::{
    is_jsonl_ext_path, is_jsonl_path, is_jsonl_zstd_path, stripped_view,
    write_jsonl_extension_from_source_with, write_jsonl_from_source_with, write_telemetry,
};
use telemetry_passes::{apply_registry, PassOutcome};

mod batch;
const USAGE: &str = "\
Usage: motorsport-telemetry <command> [options]

Inspect recordings, convert them to .telemetry or JSONL, and verify
the on-disk formats this crate writes.

Commands:
  batch      Upgrade a directory of recordings; optionally import vendor files
  inspect    Print laps, track, video, identity, and diagnostics
             for a file or every matching recording under a folder
  convert    Write .telemetry (v3 archive, default) or JSONL by suffix
  merge      Signal-align and merge a secondary recording (GPS/video/UTC)
             into a primary recording
  verify     Check .telemetry / .telemetry.jsonl /
             .zstd and flag decode faults

Run motorsport-telemetry <command> --help for that command.
Run motorsport-telemetry help <command> for the same text.

Options:
  -h, --help       Show this help
  -V, --version    Show version
";

const INSPECT_HELP: &str = "\
Usage: motorsport-telemetry inspect [options] <path>
Print laps, track, video, and identity. <path> may be one recording or a
folder. A folder is walked recursively; only recognized telemetry names
are considered, then --mask (if any) filters that set.

A diagnostics: section lists problems the reader recovered from and
plausibility findings from the validator; `none` means a clean file. With
--json each file report carries a `diagnostics` array of {severity, code,
channel, message} objects.

Arguments:
  <path>               A telemetry file, or a directory to scan

Options:
  --json               Machine-readable JSON
  --root-path <path>    Load TRACK.yml from this ancestor through each file's folder
  --ignore-track-yml    Ignore external TRACK.yml metadata
  -m, --mask <glob>    Keep files whose relative path or file name matches
                       this glob. Repeatable; a file matches if any mask
                       matches. Matching is case-insensitive. Use / in globs.
  -h, --help           Show this help

By default, only TRACK.yml beside each recording is loaded.

Globs:
  *                    Any characters except /
  **                   Any directories, including none
  ?                    One character except /
  {ld,pds}             Either alternative

Default folder filter (no --mask):
  .mp4  .pds  .ld  .vbo  .telemetry
  .telemetry.jsonl  .jsonl  .mtj  .telemetry.ext.jsonl
  and those names with .zstd / .zst

A single file still prints one report. A folder prints one report per
match; --json then wraps them:

  {\"root\",\"mask\",\"ok\",\"failed\",\"files\":[...],\"errors\":[...]}

Examples:
  motorsport-telemetry inspect run.ld
  motorsport-telemetry inspect --json run.mp4
  motorsport-telemetry inspect ~/Documents/Telemetry
  motorsport-telemetry inspect ~/Documents/Telemetry --mask '**/*.pds'
  motorsport-telemetry inspect ~/Documents --mask '**/sebring-2026/**' --mask '*.telemetry'
";

const CONVERT_HELP: &str = "\
Usage: motorsport-telemetry convert [options] <input> [output]

Convert a recording to .telemetry (a seekable v3 ZIP/zstd archive),
or to plain JSONL / an MTX sidecar when the output name says so. By default
the standard processing-pass registry runs and appends its derived
channels; every pass is lossless, and --strip-passes recovers the raw
conversion.

Arguments:
  <input>              Any supported source: .mp4 .pds .ld .vbo
                       .telemetry .telemetry.jsonl and .zstd / .zst variants
  [output]             Destination. Default: <input-file-name>.telemetry
                       next to the input file

Options:
  --archive            Explicitly request the default v3 archive
  --compression-level N  Archive zstd level 1–22 (default 11)
  --track-yml FILE     Include an optional TRACK.yml in archive output

  Explicit .telemetry.jsonl[.zstd] output still writes MTJ text.

  --no-passes          Convert the source as-is; run no passes
  --strip-passes       Drop previously applied pass outputs
  --root-path <path>   Load TRACK.yml from this ancestor through the input folder
  --ignore-track-yml   Ignore external TRACK.yml metadata

By default, only TRACK.yml beside the input recording is loaded.

Output suffix:
  .telemetry                    v3 ZIP archive of zstd-compressed JSONL members
  .telemetry.jsonl              MTJ, uncompressed UTF-8
  .telemetry.jsonl.zstd         MTJ, one zstd frame (level 11)
  .telemetry.ext.jsonl[.zstd]   MTX sidecar

The printed line is the destination path.

Examples:
  motorsport-telemetry convert run.pds
  motorsport-telemetry convert run.pds weekend.telemetry
  motorsport-telemetry convert run.pds weekend.telemetry.jsonl
  motorsport-telemetry convert run.pds weekend.telemetry.jsonl.zstd
  motorsport-telemetry convert run.pds overlay.telemetry.ext.jsonl
";

const MERGE_HELP: &str = "\
Usage: motorsport-telemetry merge [options] <primary> <secondary> [output]

Signal-align <secondary> onto <primary>'s timeline using shared driving
channels (fitting offset + linear clock skew), transfer missing channels
(such as GPS), attach affine-synced video linkage (vf + vmap), recover
GPS-locked UTC when primary lacks one, and write a merged .telemetry file.

Arguments:
  <primary>            Authoritative recording (owns timeline, laps, channels)
  <secondary>          Secondary recording (e.g. AiM SmartyCam MP4 with GPS/video)
  [output]             Destination. Default: <primary-stem>.merged.telemetry
                       next to the primary file

Options:
  --dry-run            Align and validate only; write no output file
  --json               Machine-readable JSON output
  --gps-only           Only copy GPS channels from secondary
  --all-secondary      Copy all non-empty secondary channels missing in primary
  --no-passes          Do not run the standard processing-pass registry
  --root-path <path>   Load TRACK.yml from this ancestor through the input folder
  --ignore-track-yml   Ignore external TRACK.yml metadata
  -h, --help           Show this help

Examples:
  motorsport-telemetry merge --dry-run --json run.pds run.MP4
  motorsport-telemetry merge run.pds run.MP4 merged.telemetry
  motorsport-telemetry merge --gps-only run.pds run.MP4
";

const VERIFY_HELP: &str = "\
Usage: motorsport-telemetry verify [options] <file-or-directory>...

Read-only audit of native MP4/PDS/LD/VBO recordings and each MTJ recording or MTX sidecar (plain or zstd-compressed JSONL).
Directories are scanned recursively; symlink directories are not followed.

  --track <slug>       Atlas track, e.g. road-atlanta (otherwise GPS/venue)
  --layout <id>        Atlas layout, e.g. gp (otherwise the first layout)
  --min-lap <seconds>  Minimum plausible flying lap; default length/max-speed
  --max-lap <seconds>  Slow-lap review threshold; FCY does not fail this check
  --max-speed <m/s>    Physical speed ceiling (default 120)
  --corridor <metres>  Centerline tolerance (default 30)
  --json              Stream one JSON object per file, including failures

Checks lap states, crossing evidence, numbering, timing, missing signals,
GPS circuit traversal, position jumps, stopped-on-track versus pit labels,
and fastest/valid-lap consistency. Missing GPS remains an explicit finding;
a parsed file is not a certification of physical accuracy. Pit entry/exit
landmarks do not define a surveyed pit polygon. MTX receives container checks.

Exit 1: parse/decode fault or an impossible state/physical-limit violation.
Review findings (including slow/FCY laps) do not fail. Exit 2: usage error.

Example:
  motorsport-telemetry verify --track road-atlanta --min-lap 72 --max-lap 120 --json weekend/
";

const SUSPICIOUS_CLOCK_AGE_DAYS: i64 = 365 * 2;

/// One classified lap for the `inspect` lap table.
#[derive(Debug, Clone)]
struct LapRow {
    number: i64,
    stint: u32,
    stint_lap: i64,
    kind: &'static str,
    label: String,
    start_ns: u64,
    end_ns: u64,
    duration_ns: u64,
    complete: bool,
}

#[derive(Debug)]
struct Inspection {
    file: String,
    format: String,
    source_format: String,
    source_path: String,
    passes: Vec<String>,
    identity: SourceIdentity,
    extra: serde_json::Map<String, serde_json::Value>,
    driver_ids: Vec<i64>,
    laps: usize,
    complete_laps: usize,
    flying_laps: usize,
    stints: u32,
    lap_table: Vec<LapRow>,
    fastest_lap_ns: Option<u64>,
    fastest_lap_number: Option<i64>,
    fastest_lap_label: Option<String>,
    video_included: bool,
    video_filenames: Vec<String>,
    video_file_indices: Vec<u32>,
    video_presentation_offset_ns: Option<i128>,
    session_key: Option<String>,
    car_type: Option<String>,
    car_number: Option<String>,
    car_class: Option<String>,
    track_gps: Option<(f64, f64)>,
    track_name: Option<String>,
    layout: Option<String>,
    track_length_m: Option<f64>,
    event_date: Option<String>,
    event_date_source: Option<String>,
    event_date_warning: Option<String>,
    diagnostics: Vec<Diagnostic>,
}

fn main() {
    match arguments(std::env::args_os().skip(1)) {
        Ok(Command::Help { topic }) => print!("{}", help_text(topic)),
        Ok(Command::Version) => println!("motorsport-telemetry {}", env!("CARGO_PKG_VERSION")),
        Ok(Command::Inspect {
            path,
            json,
            masks,
            root_path,
            ignore_track_yml,
        }) => {
            let options = OpenOptions {
                root_path,
                ignore_track_yml,
            };
            if let Err(error) = run_inspect(&path, json, &masks, &options) {
                eprintln!("motorsport-telemetry: {error}");
                std::process::exit(1);
            }
        }
        Ok(Command::Batch(opts)) => {
            if let Err(e) = batch::run(&opts) {
                eprintln!("batch: {e}");
                std::process::exit(1);
            }
        }
        Ok(Command::Convert {
            input,
            output,
            track_yml,
            archive,
            level,
            passes,
            root_path,
            ignore_track_yml,
        }) => match convert(
            &input,
            output.as_deref(),
            track_yml.as_deref(),
            archive,
            level,
            passes,
            &OpenOptions {
                root_path,
                ignore_track_yml,
            },
        ) {
            Ok(dest) => println!("{}", dest.display()),
            Err(error) => {
                eprintln!("motorsport-telemetry: {error}");
                std::process::exit(1);
            }
        },
        Ok(Command::Merge {
            primary,
            secondary,
            output,
            dry_run,
            json,
            policy,
            no_passes,
            root_path,
            ignore_track_yml,
        }) => {
            let open_opts = OpenOptions {
                root_path,
                ignore_track_yml,
            };
            let merge_opts = MergeOptions {
                channel_policy: policy,
                ..MergeOptions::default()
            };
            if let Err(code) = run_merge(
                &primary,
                &secondary,
                output.as_deref(),
                dry_run,
                json,
                no_passes,
                &open_opts,
                &merge_opts,
            ) {
                std::process::exit(code);
            }
        }
        Ok(Command::Verify {
            paths,
            options,
            json,
        }) => {
            let mut audit_options = TrackAuditOptions::default();
            for (key, value) in &options {
                match key.as_str() {
                    "--track" => audit_options.track = Some(value.clone()),
                    "--layout" => audit_options.layout = Some(value.clone()),
                    "--min-lap" => audit_options.min_lap_s = value.parse().ok(),
                    "--max-lap" => audit_options.max_lap_s = value.parse().ok(),
                    "--max-speed" => audit_options.max_speed_mps = value.parse().unwrap_or(120.0),
                    "--corridor" => audit_options.corridor_m = value.parse().unwrap_or(30.0),
                    _ => {}
                }
            }
            let mut targets = BTreeSet::new();
            for path in &paths {
                match collect_inspect_targets(path, &[]) {
                    Ok(files) => targets.extend(files),
                    Err(error) => {
                        eprintln!("{error}");
                        std::process::exit(1);
                    }
                }
            }
            if targets.is_empty() {
                eprintln!("no telemetry files to verify");
                std::process::exit(1);
            }
            let mut failed = 0usize;
            for path in &targets {
                match verify_with(path, &audit_options) {
                    Ok(report) => {
                        if report
                            .track_audit
                            .as_ref()
                            .is_some_and(motorsport_telemetry::TrackAuditReport::has_errors)
                        {
                            failed += 1;
                        }
                        if json {
                            println!(
                                "{}",
                                json!({"path":path,"status":if report.track_audit.as_ref().is_some_and(motorsport_telemetry::TrackAuditReport::has_errors) {"fail"} else {"parsed"},"track_audit":report.track_audit,"diagnostics":report.diagnostics.items().iter().map(|d|json!({"code":d.code,"message":d.message})).collect::<Vec<_>>() })
                            );
                        } else {
                            println!("{}", format_verify_report(path, &report));
                        }
                    }
                    Err(VerifyError::DecodeFault(diagnostics)) => {
                        failed += 1;
                        if json {
                            println!(
                                "{}",
                                json!({"path":path,"status":"fail","error":decode_fault_message(&diagnostics)})
                            );
                        }
                        eprintln!(
                            "{}: FAIL  {}",
                            path.display(),
                            decode_fault_message(&diagnostics)
                        );
                    }
                    Err(error) => {
                        failed += 1;
                        if json {
                            println!(
                                "{}",
                                json!({"path":path,"status":"fail","error":error.to_string()})
                            );
                        }
                        eprintln!("{}: FAIL  {error}", path.display());
                    }
                }
            }
            if failed > 0 {
                std::process::exit(1);
            }
        }
        Err(message) => {
            eprintln!("motorsport-telemetry: {message}");
            eprintln!();
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    }
}

fn help_text(topic: HelpTopic) -> &'static str {
    match topic {
        HelpTopic::Root => USAGE,
        HelpTopic::Inspect => INSPECT_HELP,
        HelpTopic::Convert => CONVERT_HELP,
        HelpTopic::Batch => batch::HELP,
        HelpTopic::Merge => MERGE_HELP,
        HelpTopic::Verify => VERIFY_HELP,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelpTopic {
    Batch,
    Root,
    Inspect,
    Convert,
    Merge,
    Verify,
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Batch(batch::Options),
    Help {
        topic: HelpTopic,
    },
    Version,
    Inspect {
        path: PathBuf,
        json: bool,
        masks: Vec<String>,
        root_path: Option<PathBuf>,
        ignore_track_yml: bool,
    },
    Convert {
        input: PathBuf,
        output: Option<PathBuf>,
        track_yml: Option<PathBuf>,
        archive: bool,
        level: Option<i32>,
        passes: PassMode,
        root_path: Option<PathBuf>,
        ignore_track_yml: bool,
    },
    Merge {
        primary: PathBuf,
        secondary: PathBuf,
        output: Option<PathBuf>,
        dry_run: bool,
        json: bool,
        policy: ChannelMergePolicy,
        no_passes: bool,
        root_path: Option<PathBuf>,
        ignore_track_yml: bool,
    },
    Verify {
        paths: Vec<PathBuf>,
        options: Vec<(String, String)>,
        json: bool,
    },
}

/// What `convert` does with the processing-pass registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PassMode {
    /// Run every applicable registered pass and append its channels.
    Apply,
    /// Convert the source as-is, applying nothing.
    Skip,
    /// Drop previously applied pass outputs, recovering the raw conversion.
    Strip,
}

fn arguments(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut args = args.into_iter().peekable();
    let Some(first) = args.next() else {
        return Err("missing command".into());
    };
    if first == "-h" || first == "--help" {
        return Ok(Command::Help {
            topic: HelpTopic::Root,
        });
    }
    if first == "-V" || first == "--version" {
        return Ok(Command::Version);
    }
    match first.to_string_lossy().as_ref() {
        "help" => parse_help_topic(args),
        "inspect" => parse_inspect(args),
        "convert" => parse_convert(args),
        "batch" => batch::parse(args),
        "merge" => parse_merge(args),
        "verify" => parse_verify(args),
        other if other.starts_with('-') => Err(format!("unknown option {other}")),
        other => Err(format!(
            "unknown command {other} (try inspect, convert, merge, or verify)"
        )),
    }
}

fn parse_help_topic(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut topic = HelpTopic::Root;
    for argument in args {
        let name = argument.to_string_lossy();
        if name == "-h" || name == "--help" {
            return Ok(Command::Help {
                topic: HelpTopic::Root,
            });
        }
        topic = match name.as_ref() {
            "inspect" => HelpTopic::Inspect,
            "convert" => HelpTopic::Convert,
            "batch" => HelpTopic::Batch,
            "merge" => HelpTopic::Merge,
            "verify" => HelpTopic::Verify,
            other => return Err(format!("no help topic {other}")),
        };
    }
    Ok(Command::Help { topic })
}

fn parse_inspect(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut path = None;
    let mut json = false;
    let mut masks = Vec::new();
    let mut options = OpenOptions::default();
    let mut args = args.into_iter().peekable();
    while let Some(argument) = args.next() {
        if argument == "-h" || argument == "--help" {
            return Ok(Command::Help {
                topic: HelpTopic::Inspect,
            });
        }
        if argument == "--json" {
            json = true;
            continue;
        }
        if parse_open_option(&argument, &mut args, &mut options)? {
            continue;
        }
        let text = argument.to_string_lossy();
        if text == "-m" || text == "--mask" {
            let value = args
                .next()
                .ok_or_else(|| "inspect --mask needs a glob".to_owned())?;
            masks.push(value.to_string_lossy().into_owned());
            continue;
        }
        if let Some(value) = text.strip_prefix("--mask=") {
            if value.is_empty() {
                return Err("inspect --mask needs a glob".into());
            }
            masks.push(value.to_owned());
            continue;
        }
        if text.starts_with('-') {
            return Err(format!("unknown option {text}"));
        }
        if path.replace(PathBuf::from(&argument)).is_some() {
            return Err("inspect expects one file or folder".into());
        }
    }
    path.map(|path| Command::Inspect {
        path,
        json,
        masks,
        root_path: options.root_path,
        ignore_track_yml: options.ignore_track_yml,
    })
    .ok_or_else(|| "inspect is missing a file or folder".into())
}

fn parse_convert(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut level = None;
    let mut archive = false;
    let mut track_yml = None;
    let mut positional = Vec::new();
    let mut passes = PassMode::Apply;
    let mut options = OpenOptions::default();
    let mut args = args.into_iter();
    while let Some(argument) = args.next() {
        if argument == "-h" || argument == "--help" {
            return Ok(Command::Help {
                topic: HelpTopic::Convert,
            });
        }
        if argument == "--compression-level" {
            level = Some(batch::level(args.next())?);
            continue;
        }
        if argument == "--archive" {
            archive = true;
            continue;
        }
        if argument == "--track-yml" {
            track_yml = Some(PathBuf::from(
                args.next().ok_or("--track-yml needs a file")?,
            ));
            continue;
        }
        if argument == "--no-passes" {
            passes = PassMode::Skip;
            continue;
        }
        if argument == "--strip-passes" {
            passes = PassMode::Strip;
            continue;
        }
        if parse_open_option(&argument, &mut args, &mut options)? {
            continue;
        }
        if argument.to_string_lossy().starts_with('-') {
            return Err(format!("unknown option {}", argument.to_string_lossy()));
        }
        positional.push(PathBuf::from(argument));
    }
    match positional.as_slice() {
        [input] => Ok(Command::Convert {
            input: input.clone(),
            output: None,
            passes,
            track_yml,
            archive,
            level,
            root_path: options.root_path,
            ignore_track_yml: options.ignore_track_yml,
        }),
        [input, output] => Ok(Command::Convert {
            input: input.clone(),
            output: Some(output.clone()),
            passes,
            track_yml,
            archive,
            level,
            root_path: options.root_path,
            ignore_track_yml: options.ignore_track_yml,
        }),
        [] => Err("convert is missing an input file".into()),
        _ => Err("convert expects <input> [output]".into()),
    }
}

fn parse_merge(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut positional = Vec::new();
    let mut dry_run = false;
    let mut json = false;
    let mut policy = ChannelMergePolicy::MissingNonDiagnostic;
    let mut no_passes = false;
    let mut options = OpenOptions::default();
    let mut args = args.into_iter();
    while let Some(argument) = args.next() {
        if argument == "-h" || argument == "--help" {
            return Ok(Command::Help {
                topic: HelpTopic::Merge,
            });
        }
        if argument == "--dry-run" {
            dry_run = true;
            continue;
        }
        if argument == "--json" {
            json = true;
            continue;
        }
        if argument == "--gps-only" {
            policy = ChannelMergePolicy::GpsOnly;
            continue;
        }
        if argument == "--all-secondary" {
            policy = ChannelMergePolicy::AllMissing;
            continue;
        }
        if argument == "--no-passes" {
            no_passes = true;
            continue;
        }
        if parse_open_option(&argument, &mut args, &mut options)? {
            continue;
        }
        if argument.to_string_lossy().starts_with('-') {
            return Err(format!("unknown option {}", argument.to_string_lossy()));
        }
        positional.push(PathBuf::from(argument));
    }
    match positional.as_slice() {
        [primary, secondary] => Ok(Command::Merge {
            primary: primary.clone(),
            secondary: secondary.clone(),
            output: None,
            dry_run,
            json,
            policy,
            no_passes,
            root_path: options.root_path,
            ignore_track_yml: options.ignore_track_yml,
        }),
        [primary, secondary, output] => Ok(Command::Merge {
            primary: primary.clone(),
            secondary: secondary.clone(),
            output: Some(output.clone()),
            dry_run,
            json,
            policy,
            no_passes,
            root_path: options.root_path,
            ignore_track_yml: options.ignore_track_yml,
        }),
        _ => Err("merge expects <primary> <secondary> [output]".into()),
    }
}

fn parse_open_option(
    argument: &std::ffi::OsStr,
    args: &mut impl Iterator<Item = OsString>,
    options: &mut OpenOptions,
) -> Result<bool, String> {
    if argument == "--ignore-track-yml" {
        options.ignore_track_yml = true;
        return Ok(true);
    }
    let value = if argument == "--root-path" {
        args.next()
            .ok_or_else(|| "--root-path needs a path".to_owned())?
    } else if let Some(value) = argument
        .to_str()
        .and_then(|text| text.strip_prefix("--root-path="))
    {
        OsString::from(value)
    } else {
        return Ok(false);
    };
    if value.is_empty() || value.to_string_lossy().starts_with('-') {
        return Err("--root-path needs a path".into());
    }
    options.root_path = Some(PathBuf::from(value));
    Ok(true)
}

fn parse_verify(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut paths = Vec::new();
    let mut options = Vec::new();
    let mut json = false;
    let mut args = args.into_iter();
    while let Some(argument) = args.next() {
        if argument == "-h" || argument == "--help" {
            return Ok(Command::Help {
                topic: HelpTopic::Verify,
            });
        }
        if argument == "--json" {
            json = true;
            continue;
        }
        let text = argument.to_string_lossy();
        if [
            "--track",
            "--layout",
            "--min-lap",
            "--max-lap",
            "--max-speed",
            "--corridor",
        ]
        .contains(&text.as_ref())
        {
            let value = args
                .next()
                .ok_or_else(|| format!("{text} needs a value"))?
                .to_string_lossy()
                .into_owned();
            if text != "--track" && text != "--layout" {
                let number = value
                    .parse::<f64>()
                    .map_err(|_| format!("{text} requires seconds, m/s, or metres"))?;
                if !number.is_finite() || number <= 0.0 {
                    return Err(format!("{text} must be finite and positive"));
                }
            }
            options.push((text.into_owned(), value));
            continue;
        }
        if text.starts_with('-') {
            return Err(format!("unknown option {text}"));
        }
        paths.push(PathBuf::from(argument));
    }
    if paths.is_empty() {
        return Err("verify is missing a telemetry file or directory".into());
    }
    Ok(Command::Verify {
        paths,
        options,
        json,
    })
}

fn run_inspect(
    path: &Path,
    json: bool,
    masks: &[String],
    options: &OpenOptions,
) -> Result<(), String> {
    let targets = collect_inspect_targets(path, masks)?;
    if targets.is_empty() {
        return Err(if masks.is_empty() {
            format!("no telemetry files under {}", path.display())
        } else {
            format!(
                "no telemetry files under {} matching {}",
                path.display(),
                masks.join(", ")
            )
        });
    }
    if targets.len() == 1 && path.is_file() {
        let inspection = inspect(&targets[0], options).map_err(|error| error.to_string())?;
        if json {
            print_json(&inspection);
        } else {
            print_human(&inspection);
        }
        return Ok(());
    }

    let mut files = Vec::new();
    let mut errors = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        match inspect(target, options) {
            Ok(inspection) => {
                if !json {
                    if index > 0 {
                        println!("---");
                    }
                    println!("# {}/{}  {}", index + 1, targets.len(), target.display());
                    print_human(&inspection);
                }
                files.push(inspection);
            }
            Err(error) => {
                let message = error.to_string();
                if json {
                    errors.push((target.display().to_string(), message));
                } else {
                    println!("# {}/{}  {}", index + 1, targets.len(), target.display());
                    println!("error: {message}");
                    errors.push((target.display().to_string(), message));
                }
            }
        }
    }
    if json {
        let report = json!({
            "root": path.display().to_string(),
            "mask": masks,
            "ok": files.len(),
            "failed": errors.len(),
            "files": files.iter().map(inspection_json).collect::<Vec<_>>(),
            "errors": errors.iter().map(|(file, error)| json!({
                "file": file,
                "error": error,
            })).collect::<Vec<_>>(),
        });
        println!("{report:#}");
    } else {
        println!(
            "---\nscanned {} file{}, {} error{}",
            files.len() + errors.len(),
            if files.len() + errors.len() == 1 {
                ""
            } else {
                "s"
            },
            errors.len(),
            if errors.len() == 1 { "" } else { "s" }
        );
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!("{} file(s) failed to inspect", errors.len()))
    }
}

fn collect_inspect_targets(root: &Path, masks: &[String]) -> Result<Vec<PathBuf>, String> {
    if root.is_file() {
        if !masks.is_empty() && !matches_any_mask(root, root, masks) {
            return Ok(Vec::new());
        }
        return Ok(vec![root.to_path_buf()]);
    }
    if !root.is_dir() {
        return Err(format!("not a file or directory: {}", root.display()));
    }
    let mut out = Vec::new();
    walk_inspect(root, root, masks, &mut out).map_err(|error| error.to_string())?;
    out.sort();
    Ok(out)
}

fn walk_inspect(
    root: &Path,
    dir: &Path,
    masks: &[String],
    out: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.filter_map(Result::ok).collect();
    entries.sort_by_key(fs::DirEntry::path);
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        if name == ".git" || name == "@eaDir" {
            continue;
        }
        let metadata = match entry.file_type() {
            Ok(file_type) if file_type.is_symlink() => match fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(_) => continue,
            },
            Ok(_) => match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => continue,
            },
            Err(_) => continue,
        };
        if metadata.is_dir() {
            if path
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink())
            {
                continue;
            }
            walk_inspect(root, &path, masks, out)?;
        } else if metadata.is_file()
            && is_known_telemetry_path(&path)
            && (masks.is_empty() || matches_any_mask(root, &path, masks))
        {
            out.push(path);
        }
    }
    Ok(())
}

fn is_known_telemetry_path(path: &Path) -> bool {
    if is_jsonl_path(path) || is_telemetry_ext(path) {
        return true;
    }
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("mp4" | "pds" | "ld" | "vbo")
    )
}

fn matches_any_mask(root: &Path, path: &Path, masks: &[String]) -> bool {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let relative = relative.to_string_lossy().replace('\\', "/");
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    masks.iter().any(|mask| {
        expand_braces(mask)
            .into_iter()
            .any(|pattern| glob_match(&pattern, &relative) || glob_match(&pattern, &name))
    })
}

fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(start) = pattern.find('{') else {
        return vec![pattern.to_owned()];
    };
    let Some(end) = pattern[start + 1..]
        .find('}')
        .map(|index| start + 1 + index)
    else {
        return vec![pattern.to_owned()];
    };
    if pattern[start + 1..end].contains('{') {
        return vec![pattern.to_owned()];
    }
    let prefix = &pattern[..start];
    let suffix = &pattern[end + 1..];
    let mut out = Vec::new();
    for alt in pattern[start + 1..end].split(',') {
        for expanded in expand_braces(&format!("{prefix}{alt}{suffix}")) {
            out.push(expanded);
        }
    }
    if out.is_empty() {
        vec![pattern.to_owned()]
    } else {
        out
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern = pattern.trim_start_matches("./").to_ascii_lowercase();
    let text = text.trim_start_matches("./").to_ascii_lowercase();
    glob_match_bytes(pattern.as_bytes(), text.as_bytes())
}

fn glob_match_bytes(pattern: &[u8], text: &[u8]) -> bool {
    if pattern.is_empty() {
        return text.is_empty();
    }
    if pattern == b"**" {
        return true;
    }
    if pattern.starts_with(b"**/") {
        return glob_match_bytes(&pattern[3..], text)
            || text
                .iter()
                .position(|&byte| byte == b'/')
                .is_some_and(|slash| glob_match_bytes(pattern, &text[slash + 1..]));
    }
    if pattern.starts_with(b"**") {
        return glob_match_bytes(&pattern[2..], text)
            || (!text.is_empty() && glob_match_bytes(pattern, &text[1..]));
    }
    if pattern[0] == b'*' {
        if glob_match_bytes(&pattern[1..], text) {
            return true;
        }
        return !text.is_empty() && text[0] != b'/' && glob_match_bytes(pattern, &text[1..]);
    }
    if pattern[0] == b'?' {
        return !text.is_empty() && text[0] != b'/' && glob_match_bytes(&pattern[1..], &text[1..]);
    }
    !text.is_empty() && pattern[0] == text[0] && glob_match_bytes(&pattern[1..], &text[1..])
}

fn convert(
    input: &Path,
    output: Option<&Path>,
    track_yml: Option<&Path>,
    archive: bool,
    level: Option<i32>,
    passes: PassMode,
    options: &OpenOptions,
) -> Result<PathBuf, TelemetryError> {
    let dest = output.map_or_else(|| default_telemetry_dest(input), Path::to_path_buf);
    let archive = archive || track_yml.is_some() || level.is_some() || is_telemetry_ext(&dest);
    if archive && !is_telemetry_ext(&dest) {
        return Err(TelemetryError::Unsupported(
            "archive output must end in .telemetry".into(),
        ));
    }
    let track = if let Some(yml) = track_yml {
        let mut bytes = Vec::new();
        fs::File::open(yml)
            .and_then(|f| f.take(1_048_577).read_to_end(&mut bytes))
            .map_err(telemetry_format::TelemetryFormatError::Io)?;
        motorsport_telemetry::embedded_track_layers(&bytes, &dest)?;
        Some(bytes)
    } else {
        None
    };
    let write = |src: &dyn TelemetrySource, output: &Path| {
        write_converted_as(
            src,
            output,
            &dest,
            archive,
            track.as_deref(),
            level.unwrap_or(11),
        )
    };
    let file = open_with_options(input, options)?;
    match passes {
        PassMode::Apply => {
            let (passed, reports) = apply_registry(&file)
                .map_err(|error| TelemetryError::Unsupported(error.to_string()))?;
            for report in &reports {
                match &report.outcome {
                    PassOutcome::Applied { outputs } => {
                        eprintln!("{} applied \u{2192} {}", report.label(), outputs.join(", "));
                    }
                    PassOutcome::Skipped { reason } => {
                        eprintln!("{} skipped \u{2014} {reason}", report.label());
                    }
                }
            }
            write(&passed, &dest)?;
        }
        PassMode::Skip => write(&file, &dest)?,
        PassMode::Strip => {
            let view = stripped_view(&file);
            if dest == input {
                // Write next to the destination, then swap for an in-place strip.
                let dir = dest.parent().unwrap_or_else(|| Path::new("."));
                let name = dest
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("recording");
                let temp = dir.join(format!(".{name}.strip-tmp"));
                // Use the destination suffix, even though the temporary name differs.
                write(&view, &temp)?;
                drop(view);
                drop(file);
                fs::rename(&temp, &dest).map_err(telemetry_format::TelemetryFormatError::Io)?;
            } else {
                write(&view, &dest)?;
            }
        }
    }
    Ok(dest)
}

#[allow(
    clippy::too_many_arguments,
    reason = "CLI merge command forwards parsed flags cleanly"
)]
fn run_merge(
    primary_path: &Path,
    secondary_path: &Path,
    output: Option<&Path>,
    dry_run: bool,
    as_json: bool,
    no_passes: bool,
    open_opts: &OpenOptions,
    merge_opts: &MergeOptions,
) -> Result<(), i32> {
    let primary = match open_with_options(primary_path, open_opts) {
        Ok(file) => file,
        Err(error) => {
            eprintln!("motorsport-telemetry: primary: {error}");
            return Err(1);
        }
    };
    let secondary = match open_with_options(secondary_path, open_opts) {
        Ok(file) => file,
        Err(error) => {
            eprintln!("motorsport-telemetry: secondary: {error}");
            return Err(1);
        }
    };

    if dry_run {
        match align_sources(&primary, &secondary, merge_opts) {
            Ok(report) => {
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report.to_json())
                            .unwrap_or_else(|_| report.to_json().to_string())
                    );
                } else {
                    print_alignment_report(primary_path, secondary_path, &report);
                }
                return if report.matched { Ok(()) } else { Err(1) };
            }
            Err(error) => {
                if as_json {
                    let payload = json!({
                        "matched": false,
                        "rejection_reason": error.to_string(),
                    });
                    println!("{payload}");
                } else {
                    eprintln!("motorsport-telemetry: {error}");
                }
                return Err(1);
            }
        }
    }

    let merged = match merge_sources(primary, &secondary, merge_opts) {
        Ok(merged) => merged,
        Err(MergeError::Mismatch { report, .. }) => {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report.to_json())
                        .unwrap_or_else(|_| report.to_json().to_string())
                );
            } else {
                print_alignment_report(primary_path, secondary_path, &report);
            }
            return Err(1);
        }
        Err(error) => {
            if as_json {
                let payload = json!({
                    "matched": false,
                    "rejection_reason": error.to_string(),
                });
                println!("{payload}");
            } else {
                eprintln!("motorsport-telemetry: {error}");
            }
            return Err(1);
        }
    };

    let dest = output.map_or_else(|| default_merged_dest(primary_path), Path::to_path_buf);
    let write_result = if no_passes {
        write_converted(&merged, &dest)
    } else {
        match apply_registry(&merged) {
            Ok((passed, reports)) => {
                if !as_json {
                    for report in &reports {
                        match &report.outcome {
                            PassOutcome::Applied { outputs } => {
                                eprintln!(
                                    "{} applied \u{2192} {}",
                                    report.label(),
                                    outputs.join(", ")
                                );
                            }
                            PassOutcome::Skipped { reason } => {
                                eprintln!("{} skipped \u{2014} {reason}", report.label());
                            }
                        }
                    }
                }
                write_converted(&passed, &dest)
            }
            Err(error) => Err(TelemetryError::Unsupported(error.to_string())),
        }
    };

    if let Err(error) = write_result {
        eprintln!("motorsport-telemetry: {error}");
        return Err(1);
    }

    if as_json {
        let mut obj = merged.alignment().to_json();
        if let Some(map) = obj.as_object_mut() {
            map.insert("output".to_owned(), json!(dest.display().to_string()));
            map.insert("added_channels".to_owned(), json!(merged.added_channels()));
            map.insert("utc_start_ns".to_owned(), json!(merged.utc_start_ns()));
            map.insert("timezone".to_owned(), json!(merged.timezone()));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&obj).unwrap_or_else(|_| obj.to_string())
        );
    } else {
        println!("{}", dest.display());
    }
    Ok(())
}

fn print_alignment_report(primary: &Path, secondary: &Path, report: &AlignmentReport) {
    println!("primary:   {}", primary.display());
    println!("secondary: {}", secondary.display());
    println!(
        "status:    {}",
        if report.matched {
            "MATCHED"
        } else {
            "REJECTED"
        }
    );
    if let Some(reason) = &report.rejection_reason {
        println!("reason:    {reason}");
    }
    println!(
        "offset:    {:+.4} s ({} ns)",
        report.offset_ns as f64 / 1e9,
        report.offset_ns
    );
    println!("skew:      {:+.2} ppm", report.rate_ppm);
    println!(
        "residual:  rms {:.2} ms, max {:.2} ms ({}/{} windows, mean corr {:.4})",
        report.rms_residual_ms,
        report.max_residual_ms,
        report.inlier_windows,
        report.total_windows,
        report.mean_window_corr
    );
    println!("overlap:   {:.1} s", report.overlap_ns as f64 / 1e9);
    println!("signals:   {}", report.signals_used.join(", "));
    println!(
        "channels:  {} to add ({})",
        report.planned_channels.len(),
        if report.planned_channels.is_empty() {
            "none".to_owned()
        } else {
            report.planned_channels.join(", ")
        }
    );
    println!(
        "recovery:  utc={} video={}",
        report.will_recover_utc, report.will_link_video
    );
}

fn default_merged_dest(src: &Path) -> PathBuf {
    let mut dest = src.to_path_buf();
    let stem = src
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("recording");
    dest.set_file_name(format!("{stem}.merged.telemetry"));
    dest
}

fn write_converted(source: &dyn TelemetrySource, dest: &Path) -> Result<(), TelemetryError> {
    write_converted_as(source, dest, dest, false, None, 11)
}

fn write_converted_as(
    source: &dyn TelemetrySource,
    dest: &Path,
    format_path: &Path,
    archive: bool,
    track: Option<&[u8]>,
    level: i32,
) -> Result<(), TelemetryError> {
    if is_jsonl_path(format_path) {
        let compress = is_jsonl_zstd_path(format_path);
        if is_jsonl_ext_path(format_path) {
            write_jsonl_extension_from_source_with(source, dest, compress)?;
        } else {
            write_jsonl_from_source_with(source, dest, compress)?;
        }
    } else if archive
        || format_path
            .to_string_lossy()
            .ends_with(".archive.telemetry")
    {
        telemetry_format::write_telemetry_archive_with_level(source, dest, track, level)?;
    } else {
        write_telemetry(source, dest)?;
    }
    Ok(())
}

fn default_telemetry_dest(src: &Path) -> PathBuf {
    let mut dest = src.to_path_buf();
    let name = src
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("recording");
    dest.set_file_name(format!("{name}.telemetry"));
    dest
}

fn is_telemetry_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("telemetry"))
}

/// Formats a [`VerifyReport`] as the one-line `verify` success message.
fn format_verify_report(path: &Path, report: &VerifyReport) -> String {
    let utc = report
        .utc_start_ns
        .map_or_else(|| "none".into(), |utc| utc.to_string());
    let kind = match report.kind {
        VerifyKind::Vendor => "vendor",
        VerifyKind::Mtj => "mtj",
        VerifyKind::Mtx => "mtx",
    };
    let extra = if report.kind == VerifyKind::Mtx {
        format!("  groups={}", report.sidecar_groups)
    } else {
        format!("  laps={}", report.laps)
    };
    let mut out = format!(
        "{}: {}  {kind}:{}{}  channels={} spans={} utc={} q={}{}",
        path.display(),
        if report
            .track_audit
            .as_ref()
            .is_some_and(motorsport_telemetry::TrackAuditReport::has_errors)
        {
            "FAIL"
        } else {
            "ok"
        },
        report.jsonl_version,
        if report.compressed { "  zstd" } else { "" },
        report.channels,
        report.spans,
        utc,
        report.quantum_ns,
        extra
    );
    out.push_str(&format_diagnostics_block(report.diagnostics.items()));
    if let Some(audit) = &report.track_audit {
        let _ = write!(
            out,
            "\n  track={} layout={} GPS={}/{} checked-boundaries={}",
            audit.track.as_deref().unwrap_or("unknown"),
            audit.layout.as_deref().unwrap_or("unknown"),
            audit.trusted_gps_samples,
            audit.gps_samples,
            audit.gps_checked_boundaries
        );
        for finding in &audit.findings {
            let _ = write!(
                out,
                "\n  {} {} lap={:?}: {}",
                finding.severity, finding.code, finding.lap, finding.message
            );
        }
    }
    out
}

/// One-line count of diagnostics by severity, or `none` when empty.
fn diagnostics_summary(diagnostics: &[Diagnostic]) -> String {
    if diagnostics.is_empty() {
        return "none".into();
    }
    let mut info = 0usize;
    let mut warnings = 0usize;
    let mut errors = 0usize;
    for diagnostic in diagnostics {
        match diagnostic.severity {
            Severity::Info => info += 1,
            Severity::Warning => warnings += 1,
            Severity::Error => errors += 1,
        }
    }
    let mut parts = Vec::new();
    if info > 0 {
        parts.push(format!("{info} info{}", if info == 1 { "" } else { "s" }));
    }
    if warnings > 0 {
        parts.push(format!(
            "{warnings} warning{}",
            if warnings == 1 { "" } else { "s" }
        ));
    }
    if errors > 0 {
        parts.push(format!(
            "{errors} error{}",
            if errors == 1 { "" } else { "s" }
        ));
    }
    if parts.is_empty() {
        "none".into()
    } else {
        parts.join(", ")
    }
}

/// Renders a `diagnostics:` summary line plus one indented line per finding,
/// prefixed with a newline so it can be appended to an existing report.
fn format_diagnostics_block(items: &[Diagnostic]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut out = format!("\ndiagnostics: {}", diagnostics_summary(items));
    for diagnostic in items {
        let _ = write!(out, "\n  {diagnostic}");
    }
    out
}

/// The failure message printed when a file's diagnostics imply a decode fault.
fn decode_fault_message(diagnostics: &Diagnostics) -> String {
    let mut message =
        String::from("decode fault: at least one channel was decoded at the wrong sample width");
    message.push_str(&format_diagnostics_block(diagnostics.items()));
    message
}

fn inspect(path: &Path, options: &OpenOptions) -> Result<Inspection, TelemetryError> {
    let file = open_for_inspection(path, options)?;
    let metadata = file.metadata();
    let track = file.match_track();
    let track_gps = track.as_ref().map(|context| context.gps);
    let (video_included, video_file_indices) = video_info(&file, &metadata);
    let video_filenames = if !metadata.videos.is_empty() {
        // Linked files recorded in the catalog (or header): the actual video
        // names, not the telemetry container that carries the linkage.
        metadata
            .videos
            .iter()
            .map(|video| video.filename.clone())
            .collect()
    } else if metadata.video_frame_count.is_some() {
        path.file_name()
            .map(|name| vec![name.to_string_lossy().into_owned()])
            .unwrap_or_default()
    } else if video_included {
        nearby_video_filenames(path)
    } else {
        Vec::new()
    };
    let identity = &metadata.identity;
    let car_type = extra_text_or_else(&metadata, &["car", "name"], || {
        nonempty(&identity.vehicle).or_else(|| {
            first_semantic_value(
                &file,
                &["cartype", "vehicletype", "vehiclemodel", "carmodel"],
            )
        })
    });
    let car_number = extra_text_or_else(&metadata, &["car", "number"], || {
        first_semantic_value(
            &file,
            &[
                "carnumber",
                "vehiclenumber",
                "racenumber",
                "competitionnumber",
            ],
        )
    });
    let car_class = extra_text_or_else(&metadata, &["car", "class"], || {
        first_semantic_value(
            &file,
            &["carclass", "vehicleclass", "classid", "competitionclass"],
        )
    });
    let event_date = event_date(path, &metadata);
    let diagnostics = file.validate().into_items();

    Ok(Inspection {
        file: path.to_string_lossy().into_owned(),
        format: metadata.format.clone(),
        source_format: metadata.source_format.clone(),
        source_path: metadata.source_path.clone(),
        identity: identity.clone(),
        extra: metadata.extra.clone(),
        passes: metadata
            .passes
            .iter()
            .map(motorsport_telemetry_core::AppliedPass::label)
            .collect(),
        driver_ids: metadata.driver_ids.clone(),
        laps: metadata.laps.len(),
        complete_laps: metadata.laps.iter().filter(|lap| lap.complete).count(),
        flying_laps: metadata
            .laps
            .iter()
            .filter(|lap| lap.kind.is_flying())
            .count(),
        stints: metadata.laps.iter().map(|lap| lap.stint).max().unwrap_or(0),
        lap_table: metadata
            .laps
            .iter()
            .map(|lap| LapRow {
                number: lap.number,
                stint: lap.stint,
                stint_lap: lap.stint_lap,
                kind: lap.kind.as_str(),
                label: lap.label(),
                start_ns: lap.start_ns,
                end_ns: lap.end_ns,
                duration_ns: lap.duration_ns,
                complete: lap.complete,
            })
            .collect(),
        fastest_lap_ns: metadata.fastest_lap.as_ref().map(|lap| lap.duration_ns),
        fastest_lap_number: metadata.fastest_lap.as_ref().map(|lap| lap.number),
        fastest_lap_label: metadata
            .fastest_lap
            .as_ref()
            .map(motorsport_telemetry_core::LapMetadata::label),
        video_included,
        video_filenames,
        video_file_indices,
        video_presentation_offset_ns: metadata.video_presentation_offset_ns,
        session_key: metadata.session_key.clone(),
        car_type,
        car_number,
        car_class,
        track_gps,
        track_name: extra_text_or_else(&metadata, &["track", "name"], || {
            track
                .as_ref()
                .map(|context| context.matched.track.name.to_owned())
                .or_else(|| nonempty(&identity.venue))
        }),
        layout: extra_text_or_else(&metadata, &["track", "layout"], || {
            track
                .as_ref()
                .map(|context| context.matched.layout.name.to_owned())
        }),
        track_length_m: match extra_value(&metadata, &["track", "length_m"]) {
            Some(serde_json::Value::Null) => None,
            value => value
                .and_then(serde_json::Value::as_f64)
                .or_else(|| track.and_then(|context| context.matched.layout.length_m)),
        },
        event_date: event_date.selected,
        event_date_source: event_date.source,
        event_date_warning: event_date.warning,
        diagnostics,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CivilDate {
    year: i32,
    month: u32,
    day: u32,
}

impl std::fmt::Display for CivilDate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{:04}-{:02}-{:02}",
            self.year, self.month, self.day
        )
    }
}

#[derive(Debug)]
struct EventDate {
    selected: Option<String>,
    source: Option<String>,
    warning: Option<String>,
}

fn event_date(path: &Path, metadata: &FileMetadata) -> EventDate {
    // Descriptive dates override this report, never source clocks or session keys.
    for (keys, source) in [
        (&["archive", "event_date"][..], "archive.event_date"),
        (&["date"][..], "date"),
    ] {
        let selected = extra_text(metadata, keys);
        if selected.is_some() || extra_value(metadata, keys).is_some_and(serde_json::Value::is_null)
        {
            return EventDate {
                selected,
                source: Some(source.into()),
                warning: None,
            };
        }
    }
    let telemetry = telemetry_date(metadata);
    let created = fs::metadata(path)
        .and_then(|metadata| metadata.created())
        .ok()
        .and_then(date_from_system_time);
    select_event_date(telemetry, created)
}

fn telemetry_date(metadata: &FileMetadata) -> Option<(CivilDate, String)> {
    let clock_date = metadata
        .absolute_clock
        .as_deref()
        .filter(|clock| *clock != "time_of_day")
        .and(metadata.absolute_start_ns)
        .and_then(date_from_unix_ns)
        .filter(plausible_date)
        .map(|date| {
            let clock = metadata.absolute_clock.as_deref().unwrap_or("absolute");
            (date, format!("{clock}_clock"))
        });
    clock_date.or_else(|| {
        parse_source_date(&metadata.identity.date)
            .filter(plausible_date)
            .map(|date| (date, "embedded_date".into()))
    })
}

fn select_event_date(
    telemetry: Option<(CivilDate, String)>,
    created: Option<CivilDate>,
) -> EventDate {
    // A reset file time (macOS lowers the creation time to an epoch mtime, as
    // Nix and some archivers set) says nothing about when the file was made.
    let created = created.filter(plausible_date);
    if let (Some((telemetry_date, telemetry_source)), Some(created_date)) = (&telemetry, created) {
        let age_days = days_from_civil(created_date) - days_from_civil(*telemetry_date);
        let future_days = -age_days;
        if age_days >= SUSPICIOUS_CLOCK_AGE_DAYS {
            return EventDate {
                selected: Some(created_date.to_string()),
                source: Some("file_created_at".into()),
                warning: Some(format!(
                    "rejected {telemetry_source} date {telemetry_date}: {age_days} days older than file creation"
                )),
            };
        }
        if future_days > 7 {
            return EventDate {
                selected: Some(created_date.to_string()),
                source: Some("file_created_at".into()),
                warning: Some(format!(
                    "rejected {telemetry_source} date {telemetry_date}: {future_days} days newer than file creation"
                )),
            };
        }
    }
    if let Some((date, source)) = telemetry {
        EventDate {
            selected: Some(date.to_string()),
            source: Some(source),
            warning: None,
        }
    } else {
        EventDate {
            selected: created.map(|date| date.to_string()),
            source: created.map(|_| "file_created_at".into()),
            warning: None,
        }
    }
}

fn plausible_date(date: &CivilDate) -> bool {
    (1980..=2200).contains(&date.year)
}

fn parse_source_date(value: &str) -> Option<CivilDate> {
    let separator = if value.contains('/') { '/' } else { '-' };
    let parts = value
        .split(separator)
        .map(str::trim)
        .map(str::parse::<i32>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let [first, second, third] = parts.as_slice() else {
        return None;
    };
    let (year, month, day) = if *first >= 1000 {
        (
            *first,
            u32::try_from(*second).ok()?,
            u32::try_from(*third).ok()?,
        )
    } else {
        (
            *third,
            u32::try_from(*second).ok()?,
            u32::try_from(*first).ok()?,
        )
    };
    valid_civil_date(CivilDate { year, month, day })
}

fn valid_civil_date(date: CivilDate) -> Option<CivilDate> {
    let leap = date.year % 4 == 0 && (date.year % 100 != 0 || date.year % 400 == 0);
    let days = match date.month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    (date.day > 0 && date.day <= days).then_some(date)
}

fn date_from_system_time(time: SystemTime) -> Option<CivilDate> {
    let seconds = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    date_from_unix_seconds(seconds)
}

fn date_from_unix_ns(timestamp_ns: u64) -> Option<CivilDate> {
    date_from_unix_seconds(timestamp_ns / 1_000_000_000)
}

fn date_from_unix_seconds(seconds: u64) -> Option<CivilDate> {
    let days = i64::try_from(seconds / 86_400).ok()?;
    civil_from_days(days)
}

fn days_from_civil(date: CivilDate) -> i64 {
    let year = i64::from(date.year) - i64::from(date.month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(date.month) + if date.month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month + 2) / 5 + i64::from(date.day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> Option<CivilDate> {
    let shifted = days.checked_add(719_468)?;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    valid_civil_date(CivilDate {
        year: i32::try_from(year).ok()?,
        month: u32::try_from(month).ok()?,
        day: u32::try_from(day).ok()?,
    })
}

fn open_for_inspection(
    path: &Path,
    options: &OpenOptions,
) -> Result<TelemetryFile, TelemetryError> {
    if path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("vbo"))
    {
        open_metadata_with_options(path, options)
    } else {
        open_with_options(path, options)
    }
}

fn nonempty(value: &str) -> Option<String> {
    (!value.trim().is_empty()).then(|| value.trim().to_owned())
}

/// Preserve explicit null masks, including a null on a containing object.
fn extra_value<'a>(metadata: &'a FileMetadata, path: &[&str]) -> Option<&'a serde_json::Value> {
    let (first, rest) = path.split_first()?;
    let mut value = metadata.extra.get(*first)?;
    for key in rest {
        if value.is_null() {
            return Some(value);
        }
        value = value.get(*key)?;
    }
    Some(value)
}

fn extra_text(metadata: &FileMetadata, path: &[&str]) -> Option<String> {
    match extra_value(metadata, path)? {
        serde_json::Value::String(value) => nonempty(value),
        serde_json::Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

fn extra_text_or_else(
    metadata: &FileMetadata,
    path: &[&str],
    fallback: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if extra_value(metadata, path).is_some_and(serde_json::Value::is_null) {
        None
    } else {
        extra_text(metadata, path).or_else(fallback)
    }
}

fn first_semantic_value(file: &TelemetryFile, candidates: &[&str]) -> Option<String> {
    let channels = file.channels();
    let index = names::find(channels, candidates)?;
    let channel = &channels[index];
    if channel.sample_count == 0 || channel.chunks.is_empty() {
        return None;
    }
    let value = file.decode(index, 0, 0);
    if !value.is_finite() {
        return None;
    }
    Some(if (value - value.round()).abs() < 1e-9 {
        format!("{value:.0}")
    } else {
        value.to_string()
    })
}

fn channel_values(file: &TelemetryFile, candidates: &[&str]) -> Vec<f64> {
    let Some(index) = names::find(file.channels(), candidates) else {
        return Vec::new();
    };
    let mut values = Vec::new();
    for (chunk_index, chunk) in file.channels()[index].chunks.iter().enumerate() {
        values.extend(
            (0..chunk.sample_count).map(|local_index| file.decode(index, chunk_index, local_index)),
        );
    }
    values
}

fn video_info(file: &TelemetryFile, metadata: &FileMetadata) -> (bool, Vec<u32>) {
    if metadata.video_frame_count.is_some() {
        return (true, Vec::new());
    }
    let indices = channel_values(file, &["avifileindex"])
        .into_iter()
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(|value| value.round() as u32)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let sync_present = channel_values(file, &["avisynctime", "avitime"])
        .into_iter()
        .any(|value| value.is_finite() && value.abs() > f64::EPSILON);
    let linked = sync_present || indices.iter().any(|index| *index > 0);
    (linked, if linked { indices } else { Vec::new() })
}

fn nearby_video_filenames(path: &Path) -> Vec<String> {
    let Some(parent) = path.parent() else {
        return Vec::new();
    };
    let source_stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let mut files = parent
        .read_dir()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let candidate = entry.path();
            let extension = candidate
                .extension()?
                .to_string_lossy()
                .to_ascii_lowercase();
            if !matches!(extension.as_str(), "avi" | "mp4" | "mov" | "mkv") {
                return None;
            }
            let stem = candidate
                .file_stem()?
                .to_string_lossy()
                .to_ascii_lowercase();
            (stem == source_stem || stem.starts_with(&format!("{source_stem}_")))
                .then(|| entry.file_name().to_string_lossy().into_owned())
        })
        .collect::<Vec<_>>();
    files.sort();
    files
}

fn print_human(inspection: &Inspection) {
    println!("file: {}", inspection.file);
    println!("format: {}", inspection.format);
    println!("source_format: {}", inspection.source_format);
    println!("source_path: {}", inspection.source_path);
    for (key, value) in [
        ("driver", &inspection.identity.driver),
        ("event", &inspection.identity.event),
        ("session", &inspection.identity.session),
        ("date", &inspection.identity.date),
        ("time", &inspection.identity.time),
    ] {
        if let Some(value) = nonempty(value) {
            println!("{key}: {value}");
        }
    }
    println!(
        "passes: {}",
        if inspection.passes.is_empty() {
            "none".into()
        } else {
            inspection.passes.join(", ")
        }
    );
    println!(
        "event_date: {}",
        inspection.event_date.as_deref().unwrap_or("unknown")
    );
    println!(
        "event_date_source: {}",
        inspection.event_date_source.as_deref().unwrap_or("unknown")
    );
    if let Some(warning) = &inspection.event_date_warning {
        println!("event_date_warning: {warning}");
    }
    println!("driver_id: {}", display_ids(&inspection.driver_ids));
    println!("laps: {}", inspection.laps);
    println!("complete_laps: {}", inspection.complete_laps);
    println!("flying_laps: {}", inspection.flying_laps);
    println!("stints: {}", inspection.stints);
    println!(
        "fastest_lap: {}",
        inspection
            .fastest_lap_ns
            .map_or_else(|| "unknown".into(), format_duration)
    );
    println!(
        "fastest_lap_number: {}",
        display(inspection.fastest_lap_number)
    );
    println!(
        "fastest_lap_label: {}",
        inspection.fastest_lap_label.as_deref().unwrap_or("unknown")
    );
    if !inspection.lap_table.is_empty() {
        println!("lap_table:");
        println!("  #    stint  count  kind     label         start        end     duration");
        for row in &inspection.lap_table {
            println!(
                "  {:<4} {:<6} {:<6} {:<8} {:<12} {:>9.3} {:>9.3}  {}{}",
                row.number,
                row.stint,
                row.stint_lap,
                row.kind,
                row.label,
                row.start_ns as f64 / 1e9,
                row.end_ns as f64 / 1e9,
                format_duration(row.duration_ns),
                if row.complete { "" } else { "  (partial)" }
            );
        }
    }
    println!("video_included: {}", inspection.video_included);
    println!(
        "video_filenames: {}",
        if inspection.video_included {
            display_strings(&inspection.video_filenames)
        } else {
            "none".into()
        }
    );
    if !inspection.video_file_indices.is_empty() {
        println!(
            "video_file_indices: {}",
            inspection
                .video_file_indices
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    println!(
        "video_presentation_offset_ns: {}",
        display(inspection.video_presentation_offset_ns)
    );
    println!("part_of_larger_session: unknown (single-file inspection)");
    println!(
        "session_key: {}",
        inspection.session_key.as_deref().unwrap_or("unknown")
    );
    println!(
        "car_type: {}",
        inspection.car_type.as_deref().unwrap_or("unknown")
    );
    println!(
        "car_number: {}",
        inspection.car_number.as_deref().unwrap_or("unknown")
    );
    println!(
        "car_class: {}",
        inspection.car_class.as_deref().unwrap_or("unknown")
    );
    println!(
        "track_gps: {}",
        inspection.track_gps.map_or_else(
            || "unknown".into(),
            |(latitude, longitude)| format!("{latitude:.6}, {longitude:.6}")
        )
    );
    println!(
        "track_name: {}",
        inspection.track_name.as_deref().unwrap_or("unknown")
    );
    println!(
        "layout: {}",
        inspection.layout.as_deref().unwrap_or("unknown")
    );
    println!(
        "track_length: {}",
        inspection
            .track_length_m
            .map_or_else(|| "unknown".into(), |length| format!("{length:.0} m"))
    );
    println!(
        "diagnostics: {}",
        diagnostics_summary(&inspection.diagnostics)
    );
    for diagnostic in &inspection.diagnostics {
        println!("  {diagnostic}");
    }
}

fn print_json(inspection: &Inspection) {
    println!("{:#}", inspection_json(inspection));
}

fn inspection_json(inspection: &Inspection) -> serde_json::Value {
    let video_filenames = inspection
        .video_included
        .then_some(&inspection.video_filenames)
        .filter(|filenames| !filenames.is_empty());
    let mut report = json!({
        "file": inspection.file,
        "format": inspection.format,
        "source_format": inspection.source_format,
        "source_path": inspection.source_path,
        "extra": inspection.extra,
        "passes": inspection.passes,
        "event_date": inspection.event_date,
        "event_date_source": inspection.event_date_source,
        "event_date_warning": inspection.event_date_warning,
        "driver_id": inspection.driver_ids.first(),
        "driver_ids": inspection.driver_ids,
        "laps": inspection.laps,
        "complete_laps": inspection.complete_laps,
        "flying_laps": inspection.flying_laps,
        "stints": inspection.stints,
        "lap_table": inspection
            .lap_table
            .iter()
            .map(|row| {
                serde_json::json!({
                    "number": row.number,
                    "stint": row.stint,
                    "stint_lap": row.stint_lap,
                    "kind": row.kind,
                    "label": row.label,
                    "start_ns": row.start_ns,
                    "end_ns": row.end_ns,
                    "duration_ns": row.duration_ns,
                    "duration": format_duration(row.duration_ns),
                    "complete": row.complete,
                })
            })
            .collect::<Vec<_>>(),
        "fastest_lap_ns": inspection.fastest_lap_ns,
        "fastest_lap": inspection.fastest_lap_ns.map(format_duration),
        "fastest_lap_number": inspection.fastest_lap_number,
        "fastest_lap_label": inspection.fastest_lap_label,
        "video_included": inspection.video_included,
        "video_filenames": video_filenames,
        "video_file_indices": inspection.video_file_indices,
        "video_presentation_offset_ns": inspection.video_presentation_offset_ns,
        "part_of_larger_session": null,
        "session_key": inspection.session_key,
        "car_type": inspection.car_type,
        "car_number": inspection.car_number,
        "car_class": inspection.car_class,
        "track_gps": inspection.track_gps.map(|(latitude, longitude)| json!({
            "latitude": latitude,
            "longitude": longitude,
        })),
        "track_name": inspection.track_name,
        "layout": inspection.layout,
        "track_length_m": inspection.track_length_m,
        "diagnostics": inspection
            .diagnostics
            .iter()
            .map(|diagnostic| {
                json!({
                    "severity": diagnostic.severity.name(),
                    "code": diagnostic.code,
                    "channel": diagnostic.channel,
                    "message": diagnostic.message,
                })
            })
            .collect::<Vec<_>>(),
    });
    for (key, value) in [
        ("driver", &inspection.identity.driver),
        ("event", &inspection.identity.event),
        ("session", &inspection.identity.session),
        ("date", &inspection.identity.date),
        ("time", &inspection.identity.time),
    ] {
        report[key] = json!(nonempty(value));
    }
    report
}

fn display_ids(values: &[i64]) -> String {
    if values.is_empty() {
        "unknown".into()
    } else {
        values
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn display_strings(values: &[String]) -> String {
    if values.is_empty() {
        "unknown".into()
    } else {
        values.join(", ")
    }
}

fn display<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "unknown".into(), |value| value.to_string())
}

fn format_duration(duration_ns: u64) -> String {
    let milliseconds = duration_ns / 1_000_000;
    let minutes = milliseconds / 60_000;
    let seconds = milliseconds / 1_000 % 60;
    let fraction = milliseconds % 1_000;
    format!("{minutes}:{seconds:02}.{fraction:03}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_arguments() {
        assert_eq!(
            arguments(["inspect".into(), "--json".into(), "run.ld".into()]),
            Ok(Command::Inspect {
                path: PathBuf::from("run.ld"),
                json: true,
                masks: Vec::new(),
                root_path: None,
                ignore_track_yml: false,
            })
        );
        assert_eq!(
            arguments([
                "inspect".into(),
                "--mask".into(),
                "**/*.pds".into(),
                "-m".into(),
                "*.telemetry".into(),
                "logs".into(),
            ]),
            Ok(Command::Inspect {
                path: PathBuf::from("logs"),
                json: false,
                masks: vec!["**/*.pds".into(), "*.telemetry".into()],
                root_path: None,
                ignore_track_yml: false,
            })
        );
        assert_eq!(
            arguments(["inspect".into(), "--help".into()]),
            Ok(Command::Help {
                topic: HelpTopic::Inspect
            })
        );
        assert_eq!(
            arguments(["help".into(), "convert".into()]),
            Ok(Command::Help {
                topic: HelpTopic::Convert
            })
        );
        assert_eq!(
            arguments(["convert".into(), "run.pds".into()]),
            Ok(Command::Convert {
                input: PathBuf::from("run.pds"),
                output: None,
                track_yml: None,
                archive: false,
                level: None,
                passes: PassMode::Apply,
                root_path: None,
                ignore_track_yml: false,
            })
        );
        assert_eq!(
            arguments(["convert".into(), "--no-passes".into(), "run.pds".into()]),
            Ok(Command::Convert {
                input: PathBuf::from("run.pds"),
                output: None,
                track_yml: None,
                archive: false,
                level: None,
                passes: PassMode::Skip,
                root_path: None,
                ignore_track_yml: false,
            })
        );
        assert_eq!(
            arguments([
                "convert".into(),
                "--strip-passes".into(),
                "run.telemetry".into()
            ]),
            Ok(Command::Convert {
                input: PathBuf::from("run.telemetry"),
                output: None,
                track_yml: None,
                archive: false,
                level: None,
                passes: PassMode::Strip,
                root_path: None,
                ignore_track_yml: false,
            })
        );
        assert!(arguments(["convert".into(), "--native-zip".into(), "run.pds".into()]).is_err());
        assert_eq!(
            arguments([
                "verify".into(),
                "a.telemetry".into(),
                "b.telemetry.jsonl".into()
            ]),
            Ok(Command::Verify {
                paths: vec![
                    PathBuf::from("a.telemetry"),
                    PathBuf::from("b.telemetry.jsonl"),
                ],
                options: vec![],
                json: false,
            })
        );
        assert!(arguments(Vec::<OsString>::new()).is_err());
        assert!(arguments(["inspect".into(), "one.ld".into(), "two.ld".into()]).is_err());
        assert!(arguments(["unknown".into()]).is_err());
        assert_eq!(
            arguments(["verify".into(), "--help".into()]),
            Ok(Command::Help {
                topic: HelpTopic::Verify
            })
        );
        assert!(arguments(["inspect".into(), "--mask".into()]).is_err());
    }

    #[test]
    fn parses_track_yml_options() {
        for root_args in [vec!["--root-path", "logs"], vec!["--root-path=logs"]] {
            for command in ["inspect", "convert"] {
                let args = [command, "--ignore-track-yml"]
                    .into_iter()
                    .chain(root_args.iter().copied())
                    .chain(["logs/run.pds"])
                    .map(OsString::from);
                let expected = if command == "inspect" {
                    Command::Inspect {
                        path: PathBuf::from("logs/run.pds"),
                        json: false,
                        masks: Vec::new(),
                        root_path: Some(PathBuf::from("logs")),
                        ignore_track_yml: true,
                    }
                } else {
                    Command::Convert {
                        input: PathBuf::from("logs/run.pds"),
                        output: None,
                        track_yml: None,
                        archive: false,
                        level: None,
                        passes: PassMode::Apply,
                        root_path: Some(PathBuf::from("logs")),
                        ignore_track_yml: true,
                    }
                };
                assert_eq!(arguments(args), Ok(expected));
            }
        }
        for command in ["inspect", "convert"] {
            for invalid in [
                vec![command, "--root-path"],
                vec![command, "--root-path="],
                vec![command, "--root-path", "--ignore-track-yml"],
            ] {
                assert_eq!(
                    arguments(invalid.into_iter().map(OsString::from)),
                    Err("--root-path needs a path".into())
                );
            }
        }
    }

    #[test]
    fn glob_masks_match_relative_paths() {
        assert!(glob_match("**/*.pds", "sebring/a.pds"));
        assert!(glob_match("*.pds", "a.pds"));
        assert!(!glob_match("*.pds", "sebring/a.pds"));
        assert!(glob_match("sebring-2026/**", "sebring-2026/CT5/run.pds"));
        assert!(expand_braces("**/*.{ld,pds}")
            .iter()
            .any(|pattern| glob_match(pattern, "x.LD")));
        assert!(matches_any_mask(
            Path::new("/data"),
            Path::new("/data/sebring/run.pds"),
            &["*.pds".into()]
        ));
        assert!(!matches_any_mask(
            Path::new("/data"),
            Path::new("/data/sebring/run.pds"),
            &["**/*.ld".into()]
        ));
    }

    #[test]
    fn default_convert_target_is_dot_telemetry() {
        let dest = default_telemetry_dest(Path::new("run.pds"));
        assert_eq!(dest, PathBuf::from("run.pds.telemetry"));
    }

    #[test]
    fn formats_lap_time() {
        assert_eq!(format_duration(83_456_789_000), "1:23.456");
    }
    #[test]
    fn converts_unix_days_and_source_dates() {
        let date = CivilDate {
            year: 2026,
            month: 8,
            day: 8,
        };
        assert_eq!(civil_from_days(days_from_civil(date)), Some(date));
        assert_eq!(parse_source_date("08/08/2026"), Some(date));
        assert_eq!(parse_source_date("2026-08-08"), Some(date));
    }

    #[test]
    fn rejects_a_stale_telemetry_clock_in_favor_of_creation_date() {
        let telemetry = CivilDate {
            year: 2022,
            month: 7,
            day: 1,
        };
        let created = CivilDate {
            year: 2026,
            month: 8,
            day: 8,
        };
        let selected = select_event_date(Some((telemetry, "gps_clock".into())), Some(created));
        assert_eq!(selected.selected, Some(created.to_string()));
        assert_eq!(selected.source.as_deref(), Some("file_created_at"));
        assert!(selected.warning.unwrap().contains("rejected gps_clock"));
    }

    #[test]
    fn ignores_an_epoch_creation_date() {
        let telemetry = CivilDate {
            year: 2026,
            month: 8,
            day: 1,
        };
        let epoch = CivilDate {
            year: 1970,
            month: 1,
            day: 1,
        };
        let selected = select_event_date(Some((telemetry, "gps_clock".into())), Some(epoch));
        assert_eq!(selected.selected, Some(telemetry.to_string()));
        assert_eq!(selected.warning, None);
        assert_eq!(select_event_date(None, Some(epoch)).selected, None);
    }
}

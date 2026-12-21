//! Non-destructive, per-file migration of an existing collection.
use super::{default_telemetry_dest, is_telemetry_ext, Command, HelpTopic};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use motorsport_telemetry::{open, TelemetryFile};
use std::{
    ffi::OsString,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};
use telemetry_format::{write_telemetry_archive_with_level, JsonlRecording};

pub(super) const HELP:&str="Usage: motorsport-telemetry batch ROOT [--glob PATTERN]... [--include-foreign] [--compression-level 1..22] [--dry-run]

Recursively upgrade legacy .telemetry files in place. Skip existing v3 archives.
Every replacement is validated and keeps the original alongside as FILE.bak.
An existing backup is never overwritten. Symlinks are not followed.
Optional --include-foreign imports .ld, .pds, .vbo and .mp4 beside the original
as FILE.ext.telemetry; existing outputs are not overwritten. No passes added.
Globs match relative paths or basenames, case-insensitively. Quote shell globs.
Example: motorsport-telemetry batch ./races --glob '**/*.{telemetry,ld,vbo}' --include-foreign --dry-run
";
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Options {
    root: PathBuf,
    masks: Vec<String>,
    foreign: bool,
    dry: bool,
    level: i32,
}
pub(super) fn level(arg: Option<OsString>) -> Result<i32, String> {
    arg.and_then(|s| s.to_str()?.parse().ok())
        .filter(|v| (1..=22).contains(v))
        .ok_or_else(|| "--compression-level expects 1..22".into())
}
pub(super) fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let (mut root, mut foreign, mut dry, mut compression, mut masks) =
        (None, false, false, 11, Vec::new());
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("--help" | "-h") => {
                return Ok(Command::Help {
                    topic: HelpTopic::Batch,
                })
            }
            Some("--glob") => masks.push(
                args.next()
                    .and_then(|x| x.into_string().ok())
                    .ok_or("--glob needs a UTF-8 pattern")?,
            ),
            Some("--include-foreign") => foreign = true,
            Some("--dry-run") => dry = true,
            Some("--compression-level") => compression = level(args.next())?,
            Some(x) if x.starts_with('-') => return Err(format!("unknown batch option {x}")),
            _ => {
                if root.replace(PathBuf::from(a)).is_some() {
                    return Err("batch takes one root directory".into());
                }
            }
        }
    }
    Ok(Command::Batch(Options {
        root: root.ok_or("batch needs a root directory")?,
        masks,
        foreign,
        dry,
        level: compression,
    }))
}
fn walk(dir: &Path, opts: &Options, g: &GlobSet, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let e = entry?;
        let ty = e.file_type()?;
        let p = e.path();
        if ty.is_dir() {
            if e.file_name() != ".git" && e.file_name() != "@eaDir" {
                walk(&p, opts, g, files)?;
            }
        } else if ty.is_file()
            && (is_telemetry_ext(&p)
                || opts.foreign
                    && p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                        ["vbo", "ld", "pds", "mp4"]
                            .iter()
                            .any(|x| e.eq_ignore_ascii_case(x))
                    }))
            && (g.is_empty()
                || g.is_match(p.strip_prefix(&opts.root).unwrap_or(&p))
                || g.is_match(e.file_name()))
        {
            files.push(p);
        }
    }
    Ok(())
}
type Error = Box<dyn std::error::Error>;
fn process(p: &Path, opts: &Options) -> Result<&'static str, Error> {
    let legacy = is_telemetry_ext(p);
    if legacy {
        let mut magic = [0; 4];
        fs::File::open(p)?.read_exact(&mut magic)?;
        if magic == *b"PK\x03\x04" {
            JsonlRecording::read_header_channels(p)?;
            return Ok("already v3");
        }
    }
    let dest = if legacy {
        p.to_owned()
    } else {
        default_telemetry_dest(p)
    };
    let mut backup = dest.as_os_str().to_owned();
    backup.push(".bak");
    let backup = PathBuf::from(backup);
    if legacy && backup.try_exists()? {
        return Err("backup already exists".into());
    }
    if !legacy && dest.try_exists()? {
        return Ok("destination exists");
    }
    let action = if legacy { "upgrade" } else { "import" };
    if opts.dry {
        return Ok(action);
    }
    let source: TelemetryFile = if legacy {
        let rec = JsonlRecording::open(p)?;
        if rec.is_extension() {
            return Err("not a recording (MTX sidecar)".into());
        }
        Box::new(rec)
    } else {
        open(p)?
    };
    let temp = tempfile::NamedTempFile::new_in(dest.parent().unwrap_or_else(|| Path::new(".")))?;
    write_telemetry_archive_with_level(source.as_ref(), temp.path(), None, opts.level)?;
    drop(source);
    // A partial or unreadable result must never replace the source.
    drop(JsonlRecording::open(temp.path())?);
    if legacy {
        fs::set_permissions(temp.path(), fs::metadata(p)?.permissions())?;
    }
    temp.as_file().sync_all()?;
    if legacy {
        fs::hard_link(p, &backup)?;
        temp.persist(p)?;
    } else {
        temp.persist_noclobber(&dest)?;
    }
    Ok(action)
}
pub(super) fn run(opts: &Options) -> Result<(), Error> {
    if !fs::symlink_metadata(&opts.root)?.is_dir() {
        return Err("root must be a directory, not a symlink".into());
    }
    let mut builder = GlobSetBuilder::new();
    for s in &opts.masks {
        builder.add(
            GlobBuilder::new(s)
                .case_insensitive(true)
                .literal_separator(true)
                .build()?,
        );
    }
    let mut files = Vec::new();
    walk(&opts.root, opts, &builder.build()?, &mut files)?;
    files.sort();
    let mut failed = 0;
    for p in files {
        match process(&p, opts) {
            Ok(action) => println!("{action}: {}", p.display()),
            Err(e) => {
                eprintln!("{}: {e}", p.display());
                failed += 1;
            }
        }
    }
    if failed > 0 {
        return Err(format!("{failed} file(s) failed").into());
    }
    Ok(())
}

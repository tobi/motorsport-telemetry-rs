# Motorsport Telemetry for Rust

Read motorsport recordings through one Rust API, inspect laps and video linkage,
and convert to compressed JSONL.

## Supported formats

| Format | Files | Crate |
|---|---|---|
| AiM telemetry in MP4 | `.mp4` | [`aim-telemetry`](crates/aim-telemetry) |
| Pi/Cosworth PDS | `.pds` | [`cosworth-telemetry`](crates/cosworth-telemetry) |
| MoTeC LD/LDX (read and write) | `.ld` with optional `.ldx` sidecar | [`motec-telemetry`](crates/motec-telemetry) |
| Racelogic VBOX | `.vbo` | [`racelogic-telemetry`](crates/racelogic-telemetry) |
| Telemetry JSONL (read and write) | `.telemetry`, `.telemetry.jsonl`, `.telemetry.jsonl.zstd` | [`telemetry-format`](crates/telemetry-format) |

`.telemetry` defaults to a seekable v3 ZIP archive of zstd-compressed JSONL members. Legacy single-frame recordings still open. Plain JSONL and MTX
sidecars are also supported; readers detect compression from the contents.
MTJ 2 conversion preserves original acquisition chunks, explicit integer-nanosecond
timestamps, missing samples, scalar metadata and exact lap bounds; it never
regularizes or drops colliding samples. MTJ 1 remains readable but its earlier
lattice conversion cannot recover discarded clock truth. Keep vendor originals.
See [acquisition clocks](docs/MTJ_ACQUISITION_CLOCKS.md).
Video files remain separate; their timestamps and references are preserved.

## CLI

Install from crates.io with `cargo install motorsport-telemetry`, from source
with `just install`, or run via Nix (`nix run github:tobi/motorsport-telemetry-rs`):

```sh
cargo run -p motorsport-telemetry -- inspect recording.mp4
cargo run -p motorsport-telemetry -- inspect --json recording.pds
cargo run -p motorsport-telemetry -- convert recording.pds
cargo run -p motorsport-telemetry -- convert recording.pds recording.telemetry.jsonl
cargo run -p motorsport-telemetry -- merge --dry-run --json recording.pds video.mp4
cargo run -p motorsport-telemetry -- merge recording.pds video.mp4 merged.telemetry
cargo run -p motorsport-telemetry -- verify recording.pds.telemetry
```

`convert` appends derived channels from the processing-pass registry by default.
Use `--no-passes` for a raw conversion or `--strip-passes` to remove derived
channels. The header records pass provenance and the original source identity.
`merge` signal-aligns a secondary recording (e.g. an AiM SmartyCam MP4 with GPS,
GPS-locked UTC, and video) onto a primary recording (e.g. a Cosworth PDS) using
an affine clock fit (`offset_ns` + `rate_ppm`), transfers missing channels,
attaches synced video via `vf` (with BLAKE3 hash) + affine `vmap`, recovers UTC
and venue timezone, persists `meta.merge` provenance, and runs the pass registry.
Run `motorsport-telemetry help <command>` for options and examples.

## Development

`nix develop` (or `direnv allow`) provides the pinned toolchain, `just`, Spock
and the Nix tools.

| Command | Does |
|---|---|
| `just dev <args>` | runs the CLI from the working tree |
| `just build` | builds the release CLI with Nix |
| `just check` | formatting and Clippy, no tests |
| `just test` | workspace tests and doctests |
| `just verify` | `check`, `test` and the Spock proofs; run before pushing |
| `just ci` | `verify`, `nix flake check` and `build`, as CI does |
| `just format` | formats sources and refreshes `baseline.lock` |
| `just lock` | refreshes `baseline.lock` after Cargo changes |

`just lock` runs on x86_64 Linux only, the platform
[baseline](https://github.com/ominit/baseline) plans builds for. Optional secrets
are declared in `secretspec.toml`; none are needed to build or test.

## Rust API

[`motorsport-telemetry`](crates/motorsport-telemetry) is the unified facade:

```rust,no_run
use motorsport_telemetry::{open, motorsport_telemetry_core::TelemetrySource, SourceExt};

let recording = open("run.mp4")?;
println!("{} channels", recording.channels().len());

let normalizer = recording.normalizer();
let sample = normalizer.sample(0);
println!("speed={:?} m/s", sample.speed_mps);

for lap in recording.metadata().laps.iter().filter(|lap| lap.kind.is_flying()) {
    println!("{}: {:.3}s", lap.label(), lap.duration_ns as f64 / 1e9);
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

`TelemetrySource` exposes channels in their recorded units. The normalizer
resolves common signals in fixed units and returns `None` for unknown values.
Times are file-relative integer nanoseconds; laps are classified across stints.
Counter resets enter pit or uncertain activity until a supported crossing
restores track state; delayed re-arming and movement cannot create laps.
Boundary evidence is available in metadata and MTJ headers. See the
[TLA+ recovery model](specs/laps/README.md) and the
[Spock spec and unbounded inductive proofs](spec/lap_state.spock).
Use `read_metadata` and `read_lap_metadata` for summaries, and `validate()` for
reader diagnostics and plausibility checks. Current JSONL summaries read only
the header and laps, without decoding channel values.

## Documentation

- [Client guide](docs/CLIENT_GUIDE.md): normalized signals, units, laps, clocks, video, and sessions.
- [TRACK.yml](docs/TRACK_YML.md): directory metadata, glob and conditional `when` rules (`folder`, `year`, metadata fields, conditional driver mappings), and additive tags.
- [Format guide](TELEMETRY.md): JSONL layout, sidecars, and examples.
- [JSONL specification](crates/telemetry-format/JSONL.md) and [writer schema](telemetry.schema.json).
- [Processing passes](crates/telemetry-passes): GPS quality, cleanup, and speed-derived distance.
- [Shared primitives](crates/telemetry-core) and [offline track atlas](crates/motorsport-track-atlas).

## Corpus verification

`verify` audits native sources and converted recordings without writing them.
Directories are scanned recursively, with one JSON result per file:

```sh
motorsport-telemetry verify --track road-atlanta --layout gp --min-lap 72 --max-lap 120 --json weekend/ > road-atlanta-audit.jsonl
motorsport-telemetry verify --json /mnt/nas-home/Racing/collection/ > corpus-audit.jsonl
```

Omit the track for mixed venues; native GPS/venue supplies atlas matching.
Without an explicit minimum the atlas length divided by `--max-speed` is a
loose physical lower bound. `--max-lap` produces review findings, allowing FCY.
`--corridor` controls centerline tolerance. Missing GPS, uncertain activity,
missing counters/timers/motion, possible missed crossings, multiple circuit
tours merged into an out fragment (including unrecorded pit passes), and GPS drift are
reported explicitly. Impossible interval/state/physical-limit findings fail
with exit 1; review findings do not. Parsed recordings are not certifications
of physical accuracy. The stopped-on-track kind covers observed standstill
on the circuit without inferring crash cause. Moving pit passes can be separated by a corroborated native GPS lane even when the dash counter and timer never reset; atlas-marker boundary times remain estimates. See [the model](specs/laps/README.md).

The audit also reports informational recovery observations: transient timer or
counter dropouts, ignored counter rearming and pit-lane beacons, motion departures,
and moving GPS pit passes. These preserve evidence after successful normalization.
Stored annotations are compared against fresh native recovery when lap signals
exist; disagreement requests review rather than overwriting authoritative laps.
A parsed file with missing GPS or an unidentified track is not physically certified.

For older loggers without receiver quality, unit-aware native coordinates may
identify the atlas facility. This produces `track-from-unqualified-gps` review;
these coordinates do not certify crossings, pit positions, or the chosen layout.
Private Road Atlanta acceptance checks can be rerun with:

```sh
ROAD_ATLANTA_CORPUS=/path/to/weekend cargo test --release -p motorsport-telemetry --test road_atlanta_verify -- --ignored
```

Native numbered counter aliases such as `Lap_Number_001` participate in counter
selection; a suffix cannot silently discard stationary reset evidence. When
native receiver-qualified GPS identifies a facility and the dash reference is
absent, complete candidates also obey the shortest atlas layout / 120 m/s
physical floor. This rejects impossible complete laps without setting a slow
lap cutoff or assuming a layout from GPS alone.

For a bounded NanoClimb experiment on MTJ grid writes, run
`scripts/nanoclimb-mtj.sh`. It snapshots committed HEAD, tests
`telemetry-format`, then minimizes the median of five release-mode writes of
four million samples. The default is one five-minute leg with one worker on
`vllm/current`. Set `NANOCLIMB` and `NANOCLIMB_NC` to override the
executables, or `LEGS` and `LEG_SECONDS` to change the search budget. Review
the printed temporary workspace; candidates never modify the source checkout.

New in 1.5: [seekable v3 archive, sparse channels and embedded TRACK.yml](docs/TELEMETRY_ARCHIVE.md).

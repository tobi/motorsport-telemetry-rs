# Seekable .telemetry archive (v3)
Since 1.5.0, `motorsport-telemetry convert in.ld out.telemetry` writes v3.
Optionally add `--track-yml FILE` and `--compression-level N` (1–22, default 11).
Existing MTJ and MTX files remain readable without migration. Explicit
`.telemetry.jsonl[.zstd]` output writes MTJ 2 for older consumers.

For a collection, preview the recursive migration first:

    motorsport-telemetry batch ./races --glob '**/*.{telemetry,ld,vbo}' --include-foreign --compression-level 11 --dry-run

Remove `--dry-run` to apply. Existing v3 files are skipped even at a different
requested level. Each legacy recording gets a sibling `.bak` hard link before
atomic replacement; this requires a filesystem supporting hard links. A file
that cannot be decoded or backed up is left intact. Vendor inputs are never
modified and existing import destinations are skipped. Migration adds no
processing passes. The command exits nonzero if any file fails.

ZIP64, compression method 93. Each member is
independently readable; no extraction to disk is required. The writer finalizes
the ZIP directory on close. The current selective reader requires a completed,
seekable archive, not a live network stream. ZIP tools need zstd support.

* `header.jsonl`: first line `{"archive":3}`; subsequent JSON tuples
  `["set",key,value]` introduce a field exactly once. An array introduced
  as `[]` can grow via `["add",key,item]`. Fields are the MTJ 2 header
  fields plus `laps`. The `ch` array is the ordered directory. Directory and
  lap reads never visit sample members.
* `channels/000106-gear.jsonl`: zero-based directory ordinal (minimum six
  digits) plus a descriptive ASCII handle: lowercase alphanumerics, other
  runs become a hyphen between terms, stop once the handle reaches 64 bytes,
  fallback "channel". The exact Unicode name lives in the descriptor. Ordinals
  disambiguate collisions. First line: MTJ channel metadata with empty `v`
  and no `ts`. Following lines append samples via `{"values":[...]}` or
  `{"repeat":377,"value":0}`. Blocks expand to 1–4096 observations. Nulls
  are acquired missing values, never skipped instants. The clock descriptor
  retains all run boundaries; explicit clocks have `{"times":[...]}` blocks,
  including an empty block for an empty explicit channel. No interpolation.
  Directory, descriptors, counts and explicit clocks must agree.
* Optional `spans.jsonl`: one ordinary MTJ span per line.
* Optional `TRACK.yml`: up to 1 MiB, preserved verbatim. Facade metadata
  starts from embedded MTJ metadata, applies the YAML member (rules match
  the archive basename, no virtual parent folders), then external TRACK.yml
  layers. Ignoring external metadata does not suppress the embedded member.
  Low-level telemetry-format callers can retrieve the member as bytes.

Rust: `motorsport_telemetry::open_archive_named(path, &["Gear"], &options)`
or `open_archive_channels(path, &[106], &options)`. Results follow request
order. Sample memory scales with selected channels; eager decoding is bounded
to 256 Mi samples per request. Ordinary open loads all channels. Full and
selective reads include spans. This is a seekability format, not a promise
that every archive is smaller. Native-content fingerprints compare v3 members independently of compression; v2 and v3 fingerprints are not interchangeable.

## Large-file check on dev

Converted two 501-channel MoTeC LD stints with the release CLI, no passes,
zstd level 11, on the same machine. One timed write per format (archive first
on Le Mans, legacy first on Daytona). Le Mans: 444.4 MB / 75.2 s legacy,
448.2 MB / 69.5 s archive. Daytona: 373.8 MB / 57.4 s legacy, 376.8 MB /
54.2 s archive. Re-exporting each pair to plain MTJ produced identical bytes.
Peak process RSS with the read_channels example: 1,329–1,455 MiB for the
legacy full read, 4.7 MiB for v3 Gear only. Warm Gear reads including process
launch took 4.6–4.7 ms (median of 11 repeats). Full v3 reads did not improve
materialization memory appreciably. These figures describe the JSONL + exact
run representation, not the earlier binary-predictor experiment.

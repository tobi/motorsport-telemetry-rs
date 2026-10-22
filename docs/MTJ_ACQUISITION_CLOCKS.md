# MTJ 2 acquisition-clock preservation

Implementation climb, approved by the consuming Omatrack task: MTJ 1's
single lattice cannot represent native explicit stamps, multiple chunk
periods/gaps or exact arbitrary lap bounds. MTJ 2 retains the compressed JSONL
container but records `q: 1` and exact source bounds. MTX 1 remains unchanged.

A recording channel keeps `n`, `u`, `hz`, `t0`, `v`; `clk` carries `id`, scalar
`ty` (core stable code 0–7), unit provenance `us`, exclusive channel `dur`,
`runs` as `[time_base_ns, sample_period_ns, sample_count]`, and `explicit`.
Values remain channel-global in chunk order, including recorded NaN as null.
Grid mode uses original runs; explicit mode additionally stores integer `ts`
(one actual source stamp per value). Missing acquisition ranges are not
filled. Native scalar metadata keeps discrete interpolation discrete.

The sixth `ch` directory element is the same `clk` descriptor: header-only
reads retain the original chunk periods, counts, duration and scalar metadata
without parsing sample lines or timestamps. Full readers validate descriptor,
counts/overflow/order, stamp length/order, and header/body agreement. Old
readers reject version 2 rather than silently applying version-1 semantics;
new readers retain immutable version-1 evidence. No source is rewritten.

Verification: chunk gaps, explicit jitter, recorded NaN, all-NaN and empty
channels, integer and float-backed discrete state, exact nanosecond lap ends,
malformed count/overflow/stamp/header conflicts, header-only corrupt-body
control, video-clock preservation, complete format/workspace tests/clippy,
and copied Run1/Run4 exact acquisition queries before publication. Then advance
the consuming Omatrack latest-master lock, invalidate lossy caches with that
revision and require its fresh-conversion all-activity normalized physical-time
oracle before claiming the consumer fixed. No private dependency override.

# motorsport-track-atlas

Offline Rust access to the pinned `tobi/track-atlas` dataset.

```rust
use motorsport_track_atlas::match_track;

let matched = match_track(43.7978, -87.9899, 20_000.0).unwrap();
assert_eq!(matched.track.slug, "road-america");
assert_eq!(matched.layout.length_m, Some(6514.0));
```

Each layout exposes official length, direction, embedded centerline `GeoJSON`,
point layers such as corners/start-finish/pit markers, and range layers such as
timing sectors and complexes. Each facility also carries its IANA timezone
(`timezone_for_venue("Sebring")` → `America/New_York`).

`context_layers("spa-francorchamps")` returns the facility's optional terrain
contours and mapped surroundings (roads, buildings, runoff) as `GeoJSON`, for
drawing quietly behind a lap. They are stored compressed; `ContextLayer::geojson`
unpacks one. Each layer carries its own attribution, which must be shown with it;
surroundings are `ODbL`. A facility may have none.

The dataset is committed and generated before publication, so crate builds are
offline and reproducible. Refresh it explicitly with:

```sh
python scripts/update_track_atlas.py /path/to/track-atlas
```

See the workspace [attribution notice](https://github.com/tobi/motorsport-telemetry-rs/blob/master/ATTRIBUTION.md)
for `ODbL` and upstream data attribution.

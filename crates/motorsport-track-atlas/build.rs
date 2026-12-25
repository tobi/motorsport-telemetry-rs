//! Generate the embedded track catalog from the checked-in atlas data.

#![allow(
    clippy::expect_used,
    clippy::print_stdout,
    reason = "build script: panics fail the build; cargo: directives go to stdout"
)]

use serde_json::Value;
use std::fmt::Write;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn q(value: &str) -> String {
    format!("{value:?}")
}

/// The facility's context layers. Their sidecars are copied beside the generated catalog.
fn context_layers(track: &Value, out: &Path) -> String {
    let mut code = String::new();
    for layer in track["context"]["layers"].as_array().into_iter().flatten() {
        let text = |value: &Value| q(value.as_str().expect("context layer text"));
        let file = layer["file"].as_str().expect("context layer file");
        let name = file.replace('/', "_");
        fs::copy(Path::new("data").join(file), out.join(&name)).expect("copy context sidecar");
        write!(
            code,
            "ContextLayer {{ id: {}, version: {}, attribution: {}, license: {}, compressed: include_bytes!(concat!(env!(\"OUT_DIR\"), {})) }},",
            text(&layer["id"]),
            layer["version"].as_u64().expect("context layer version"),
            text(&layer["source"]["attribution"]),
            text(&layer["source"]["license"]),
            q(&format!("/{name}"))
        )
        .expect("append generated context layer");
    }
    code
}

fn main() {
    println!("cargo:rerun-if-changed=data/tracks.jsonl");
    println!("cargo:rerun-if-changed=data/track-atlas-revision.txt");
    println!("cargo:rerun-if-changed=data/context");
    let input = fs::read_to_string("data/tracks.jsonl").expect("read track-atlas tracks.jsonl");
    let revision = fs::read_to_string("data/track-atlas-revision.txt")
        .expect("read track-atlas revision")
        .trim()
        .to_owned();
    let out = PathBuf::from(env::var("OUT_DIR").expect("Cargo OUT_DIR"));
    let mut tracks = String::new();
    let mut contexts = String::new();
    for line in input.lines().filter(|line| !line.trim().is_empty()) {
        let track: Value = serde_json::from_str(line).expect("parse track-atlas JSONL");
        let slug = track["slug"].as_str().expect("track slug");
        let name = track["name"].as_str().expect("track name");
        let lat = track["location"]["lat"].as_f64().expect("track latitude");
        let lon = track["location"]["lon"].as_f64().expect("track longitude");
        let country = track["country"].as_str().unwrap_or("");
        let timezone = track["location"]["timezone"].as_str().unwrap_or("");
        let aka = track["aka"]
            .as_array()
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str())
                    .map(q)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let layouts = track["layouts"].as_array().expect("track layouts");
        let mut layout_code = String::new();
        for layout in layouts {
            let id = layout["id"].as_str().expect("layout id");
            let layout_name = layout["name"].as_str().expect("layout name");
            let length = layout["length_m"].as_f64();
            let direction = layout["direction"].as_str();
            let centerline = layout["geometry"]["centerline"].as_str().unwrap_or("");
            let centerline_geojson = serde_json::to_string(
                layout
                    .get("centerline_geojson")
                    .expect("embedded centerline geometry"),
            )
            .expect("serialize centerline geometry");
            let points = layout["point_layers"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let ranges = layout["range_layers"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let points_json = serde_json::to_string(&points).expect("serialize point layers");
            let ranges_json = serde_json::to_string(&ranges).expect("serialize range layers");
            write!(
                layout_code,
                "Layout {{ id: {}, name: {}, length_m: {}, direction: {}, centerline: {}, centerline_geojson: {}, point_layers_json: {}, range_layers_json: {} }},",
                q(id),
                q(layout_name),
                length.map_or_else(|| "None".into(), |value| format!("Some({value:?})")),
                direction.map_or_else(|| "None".into(), |value| format!("Some({})", q(value))),
                q(centerline),
                q(&centerline_geojson),
                q(&points_json),
                q(&ranges_json)
            ).expect("append generated layout");
        }
        let layers = context_layers(&track, &out);
        if !layers.is_empty() {
            write!(contexts, "({}, &[{layers}]),", q(slug)).expect("append generated context");
        }
        write!(
            tracks,
            "Track {{ slug: {}, name: {}, aka: &[{aka}], country: {}, timezone: {}, latitude: {lat}, longitude: {lon}, layouts: &[{layout_code}] }},",
            q(slug), q(name), q(country), q(timezone)
        ).expect("append generated track");
    }
    let output = format!(
        "/// Upstream track-atlas Git revision used to generate this catalog.\npub const TRACK_ATLAS_REVISION: &str = {};\n/// Complete generated track catalog. Prefer [`tracks`] for normal access.\npub static TRACKS: &[Track] = &[{}];\nstatic CONTEXTS: &[(&str, &[ContextLayer])] = &[{}];\n",
        q(&revision),
        tracks,
        contexts
    );
    fs::write(out.join("track_atlas.rs"), output).expect("write generated track atlas");
}

//! Read just the specified archive ordinals (all channels when omitted).
#![allow(
    clippy::print_stdout,
    reason = "CLI example reports selected directory entries"
)]
use motorsport_telemetry_core::TelemetrySource;
use telemetry_format::{open_archive_channels, JsonlRecording};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("usage: read_channels FILE [INDEX ...]")?;
    let ids = args.map(|s| s.parse()).collect::<Result<Vec<usize>, _>>()?;
    let rec = if ids.is_empty() {
        JsonlRecording::open(path)?
    } else {
        open_archive_channels(path, &ids)?
    };
    for ch in rec.channels() {
        println!("{}\t{}", ch.name, ch.sample_count);
    }
    Ok(())
}

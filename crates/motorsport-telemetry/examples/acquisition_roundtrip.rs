//! Read-only copied-real acquisition clock oracle; output must be new.
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::float_cmp,
    reason = "explicit audit example"
)]
use motorsport_telemetry::{motorsport_telemetry_core::TelemetrySource, open};
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 3 {
        return Err("expected copied source and new output".into());
    }
    if std::path::Path::new(&args[2]).exists() {
        return Err("output must be new".into());
    }
    let original = open(&args[1])?;
    telemetry_format::write_telemetry(original.as_ref(), &args[2])?;
    let native = open(&args[2])?;
    let mut samples = 0u64;
    let mut queries = 0u64;
    if original.channels().len() != native.channels().len() {
        return Err("channel count differs".into());
    }
    if original.metadata().laps != native.metadata().laps {
        return Err("lap bounds differ".into());
    }
    for (i, (a, b)) in original
        .channels()
        .iter()
        .zip(native.channels())
        .enumerate()
    {
        if a.name != b.name
            || a.unit != b.unit
            || a.unit_source != b.unit_source
            || a.sample_type != b.sample_type
            || a.sample_count != b.sample_count
            || a.duration_ns != b.duration_ns
            || a.chunks.len() != b.chunks.len()
        {
            return Err(format!("channel {i} metadata differs").into());
        }
        for (j, c) in a.chunks.iter().enumerate() {
            let d = &b.chunks[j];
            if c.time_base_ns != d.time_base_ns
                || c.sample_period_ns != d.sample_period_ns
                || c.sample_count != d.sample_count
            {
                return Err(format!("channel {i} chunk differs").into());
            }
            for k in 0..c.sample_count {
                let t = original.sample_time_ns(i, j, k);
                if t != native.sample_time_ns(i, j, k) {
                    return Err(format!("channel {i} stamp differs").into());
                }
                samples += 1;
                for at in [
                    t.saturating_sub(1),
                    t,
                    t.saturating_add(1),
                    t.saturating_add(c.sample_period_ns / 2),
                ] {
                    for linear in [false, true] {
                        let x = original.sample_at(i, at, linear);
                        let y = native.sample_at(i, at, linear);
                        let same = match (x, y) {
                            (None, None) => true,
                            (Some(x), Some(y)) => x == y || x.is_nan() && y.is_nan(),
                            _ => false,
                        };
                        if !same {
                            return Err(format!("channel {i} query differs at ns {at}").into());
                        }
                        queries += 1;
                    }
                }
            }
        }
    }
    println!("{{\"passed\":true,\"channels\":{},\"laps\":{},\"samples\":{samples},\"queries\":{queries}}}",original.channels().len(),original.metadata().laps.len());
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1)
    }
}

#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::unreadable_literal,
    clippy::float_cmp,
    reason = "benchmark example"
)]

use motorsport_telemetry_core::{SampleType, TelemetrySource};
use std::io::Write;
use std::time::Instant;
use telemetry_format::{write_jsonl_from_source_with, JsonlRecording};

fn build_synthetic_mtj(channels: usize, samples_per_channel: usize, explicit_ts: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(channels * samples_per_channel * 8);
    let dur_ns = (samples_per_channel as u64) * 10_000_000;
    writeln!(
        out,
        "{{\"mtj\":2,\"q\":1,\"dur\":{dur_ns},\"utc\":1742040000000000000,\"tz\":\"UTC\"}}"
    )
    .unwrap();
    writeln!(out, "[]").unwrap();
    for ch in 0..channels {
        write!(
            out,
            "{{\"n\":\"Ch_{ch:02}\",\"hz\":100,\"u\":\"km/h\",\"vis\":1"
        )
        .unwrap();
        if explicit_ts {
            let ty = SampleType::F64.code();
            write!(
                out,
                ",\"clk\":{{\"id\":{ch},\"ty\":{ty},\"us\":\"declared\",\"dur\":{dur_ns},\"explicit\":true,\"runs\":[[0,10000000,{samples_per_channel}]]}}"
            )
            .unwrap();
        }
        write!(out, ",\"v\":[").unwrap();
        for i in 0..samples_per_channel {
            if i > 0 {
                out.push(b',');
            }
            if i % 997 == 0 {
                out.extend_from_slice(b"null");
            } else if ch % 3 == 0 {
                write!(out, "{}", (i as i64 % 300) - 50).unwrap();
            } else {
                write!(out, "{:.3}", (i as f64 * 0.0137 + ch as f64) % 250.0).unwrap();
            }
        }
        out.push(b']');
        if explicit_ts {
            write!(out, ",\"ts\":[").unwrap();
            for i in 0..samples_per_channel {
                if i > 0 {
                    out.push(b',');
                }
                write!(out, "{}", (i as u64) * 10_000_000).unwrap();
            }
            out.push(b']');
        }
        out.extend_from_slice(b"}\n");
    }
    out
}

fn main() {
    let grid_bytes = build_synthetic_mtj(40, 100_000, false);
    let grid_samples = 40 * 100_000usize;
    let t0 = Instant::now();
    let rec = JsonlRecording::from_bytes("grid.telemetry.jsonl", &grid_bytes).unwrap();
    let grid_dt = t0.elapsed();
    assert_eq!(rec.channels().len(), 40);
    println!(
        "grid decode (4M samples, {:.1} MB): {:?} ({:.1} Msamples/s, {:.1} MB/s)",
        grid_bytes.len() as f64 / 1e6,
        grid_dt,
        grid_samples as f64 / 1e6 / grid_dt.as_secs_f64(),
        grid_bytes.len() as f64 / 1e6 / grid_dt.as_secs_f64(),
    );

    let tmp_plain = std::env::temp_dir().join("bench_jsonl_out.telemetry.jsonl");
    let t1 = Instant::now();
    write_jsonl_from_source_with(&rec, &tmp_plain, false).unwrap();
    let write_dt = t1.elapsed();
    let written_len = std::fs::metadata(&tmp_plain).unwrap().len();
    let _ = std::fs::remove_file(&tmp_plain);
    println!(
        "grid write  (4M samples, {:.1} MB): {:?} ({:.1} Msamples/s, {:.1} MB/s)",
        written_len as f64 / 1e6,
        write_dt,
        grid_samples as f64 / 1e6 / write_dt.as_secs_f64(),
        written_len as f64 / 1e6 / write_dt.as_secs_f64(),
    );
    drop(rec);

    let ts_bytes = build_synthetic_mtj(10, 100_000, true);
    let ts_samples = 10 * 100_000usize;
    let t2 = Instant::now();
    let ts_rec = JsonlRecording::from_bytes("ts.telemetry.jsonl", &ts_bytes).unwrap();
    let ts_dt = t2.elapsed();
    assert_eq!(ts_rec.channels().len(), 10);
    println!(
        "ts   decode (1M samples+ts, {:.1} MB): {:?} ({:.1} Msamples/s, {:.1} MB/s)",
        ts_bytes.len() as f64 / 1e6,
        ts_dt,
        ts_samples as f64 / 1e6 / ts_dt.as_secs_f64(),
        ts_bytes.len() as f64 / 1e6 / ts_dt.as_secs_f64(),
    );
}

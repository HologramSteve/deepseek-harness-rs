//! `dsh-session-open`: cold read-only open of one current-generation JSONL Session plus the
//! `sessionStats` and `turnOutline` folds, the native counterpart of
//! `rust/bench/session-open-baseline.ts measure`.
//!
//! Usage: `dsh-session-open <root> [session-id] [--compression zstd|none]`. Prints one JSON line
//! with timings, event count, peak RSS, and both projection views.

use dsh_compaction_image_offload::ImageOffloadProjection;
use dsh_session_data_persisted::open_read;
use dsh_session_persistence_jsonl::layout::JsonlCompression;
use dsh_session_persistence_jsonl::JsonlReader;
use dsh_session_projection::{ProjectionFold, ProjectionUnit};
use dsh_session_stats::SessionStats;
use dsh_session_turn_outline::TurnOutline;
use std::process::ExitCode;
use std::time::Instant;

fn peak_rss_mb() -> f64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else { return 0.0 };
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.trim().trim_end_matches("kB").trim().parse::<f64>().ok())
        .map_or(0.0, |kb| kb / 1024.0)
}

fn cpu_ms() -> f64 {
    // utime and stime are fields 14 and 15 of /proc/self/stat, in clock ticks (100 Hz on Linux).
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else { return 0.0 };
    let Some(after_name) = stat.rsplit_once(')').map(|(_, rest)| rest) else { return 0.0 };
    let fields: Vec<&str> = after_name.split_whitespace().collect();
    let ticks = |index: usize| fields.get(index).and_then(|value| value.parse::<f64>().ok()).unwrap_or(0.0);
    (ticks(11) + ticks(12)) * 10.0
}

fn run() -> Result<String, String> {
    let mut args = std::env::args().skip(1);
    let mut positional = Vec::new();
    let mut compression = JsonlCompression::Zstd;
    while let Some(arg) = args.next() {
        if arg == "--compression" {
            compression = match args.next().as_deref() {
                Some("zstd") => JsonlCompression::Zstd,
                Some("none") => JsonlCompression::None,
                other => return Err(format!("unknown compression {other:?}")),
            };
        } else {
            positional.push(arg);
        }
    }
    let root = positional.first().ok_or("usage: dsh-session-open <root> [session-id] [--compression zstd|none]")?;
    let id = positional.get(1).map_or("bench-session", String::as_str);

    let cpu_started = cpu_ms();
    let started = Instant::now();
    let log = open_read(&JsonlReader::new(root, compression), id, &[&ImageOffloadProjection]).map_err(|error| error.to_string())?;
    let open_ms = started.elapsed().as_secs_f64() * 1e3;
    let projection_started = Instant::now();
    let mut stats = ProjectionFold::<SessionStats>::default();
    let mut outline = ProjectionFold::<TurnOutline>::default();
    for event in log.events() {
        stats.push(&event);
        outline.push(&event);
    }
    let (stats, outline) = (stats.finish(), outline.finish());
    let projection_ms = projection_started.elapsed().as_secs_f64() * 1e3;
    let total_ms = started.elapsed().as_secs_f64() * 1e3;
    let cpu = cpu_ms() - cpu_started;

    let mut out = format!(
        "{{\"impl\":\"rust\",\"cpus\":{},\"events\":{},\"openMs\":{open_ms},\"projectionMs\":{projection_ms},\"totalMs\":{total_ms},\"cpuMs\":{cpu},\"peakRssMb\":{}",
        std::thread::available_parallelism().map_or(1, usize::from),
        log.len(),
        peak_rss_mb()
    );
    out.push_str(",\"sessionStats\":");
    SessionStats::write_view(&stats.state, &mut out);
    out.push_str(",\"turnOutline\":");
    TurnOutline::write_view(&outline.state, &mut out);
    let errors: Vec<_> = [stats.error, outline.error].into_iter().flatten().collect();
    for error in &errors {
        eprintln!("{error}");
    }
    out.push_str(&format!(",\"projectionErrors\":{}}}", errors.len()));
    Ok(out)
}

fn main() -> ExitCode {
    match run() {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("dsh-session-open: {error}");
            ExitCode::FAILURE
        }
    }
}

//! Artifact tracking behind flags: off unless `LARP_ARTIFACT_DIR` names a folder.
//!
//! - `LARP_ARTIFACT_HITCH_MS` (200 by default, 0 turns it off): a frame that took
//!   longer than this gets its picture saved by [`crate::capture`] and a row in
//!   `hitch.csv`.
//! - `artifacts-mem.csv`: one row a second with the card's memory, the pools and
//!   the host pipelines.
//! - `mark-<time>.txt` written by [`mark`]: the moment, the memory line and the
//!   tail of the run's journal (`LARP_ARTIFACT_LOG`), with a frame captured.
//!
//! Everything here is a no-op when the folder is not set, so the stock build's
//! behaviour is untouched.

use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// The folder artifacts go to (`LARP_ARTIFACT_DIR`), if the flags are on.
pub(crate) fn folder() -> Option<&'static PathBuf> {
    static FOLDER: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    FOLDER
        .get_or_init(|| {
            let dir = std::env::var_os("LARP_ARTIFACT_DIR").map(PathBuf::from)?;
            if dir.as_os_str().is_empty() {
                return None;
            }
            let _ = std::fs::create_dir_all(&dir);
            tracing::info!(dir = %dir.display(), "artifacts: on (hitch frames, memory csv, marks)");
            Some(dir)
        })
        .as_ref()
}

/// Artifacts are on.
pub fn on() -> bool {
    folder().is_some()
}

/// A hitch longer than this saves the frame (`LARP_ARTIFACT_HITCH_MS`).
fn hitch_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("LARP_ARTIFACT_HITCH_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(200)
    })
}

/// Seconds since the epoch with milliseconds, for the CSV files.
pub(crate) fn now_seconds() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    format!("{}.{:03}", now.as_secs(), now.subsec_millis())
}

/// Milliseconds since the first artifact, for relative columns.
pub(crate) fn since_start_ms() -> u128 {
    static START: std::sync::OnceLock<SystemTime> = std::sync::OnceLock::new();
    let start = *START.get_or_init(SystemTime::now);
    SystemTime::now().duration_since(start).map_or(0, |d| d.as_millis())
}

fn append(path: &std::path::Path, line: &str) {
    match std::fs::OpenOptions::new().create(true).append(true).open(path) {
        Ok(mut file) => {
            if let Err(e) = writeln!(file, "{line}") {
                tracing::warn!(file = %path.display(), "artifacts: write failed: {e}");
            }
        }
        Err(e) => tracing::warn!(file = %path.display(), "artifacts: open failed: {e}"),
    }
}

/// A frame over the threshold: its picture (through the capture machinery) and a
/// row in `hitch.csv`.
pub(crate) fn on_hitch(dt_ms: f64, draws: u64) {
    let Some(dir) = folder() else { return };
    if dt_ms < hitch_ms() as f64 {
        return;
    }
    write_hitch_row(dir, dt_ms, draws);
    // The capture machinery saves `frame-<n>.png` into its own folder; the
    // launcher points LARP_CAPTURE at the same directory when artifacts are on.
    crate::capture::key();
    tracing::warn!(dt_ms = format_args!("{dt_ms:.1}"), draws, "artifact: hitch frame requested");
}

/// The row itself, so a test can check the file without the flags.
fn write_hitch_row(dir: &std::path::Path, dt_ms: f64, draws: u64) {
    append(&dir.join("hitch.csv"), &format!("{},{:.1},{},{}", now_seconds(), dt_ms, draws, since_start_ms()));
}

/// A row of `artifacts-mem.csv` (the header goes in with the first one).
pub(crate) fn memory_row(row: &str) {
    let Some(dir) = folder() else { return };
    let path = dir.join("artifacts-mem.csv");
    if !path.exists() {
        append(
            &path,
            "time,ms,card_mb,budget_mb,pool_mb,pool_budget_mb,free_mb,heaps_mb,taken_mb,kept_mb,dropped,no_room,refused,level,pipelines,pools",
        );
    }
    append(&path, row);
}

/// A row of `audit.csv` (the residency audit's per-frame numbers): time, ms,
/// stages, stages with a gone range, views asked, views meeting the arena,
/// misses, bytes missed, texture touches.
pub(crate) fn audit_row(row: &str) {
    let Some(dir) = folder() else { return };
    let path = dir.join("audit.csv");
    if !path.exists() {
        append(
            &path,
            "time,ms,stages,stages_missing,views,candidates,missing,bytes,touches",
        );
    }
    append(&path, row);
}


/// The last `lines` lines of the run's journal (`LARP_ARTIFACT_LOG`), if named.
fn journal_tail(lines: usize) -> String {
    let Some(path) = std::env::var_os("LARP_ARTIFACT_LOG") else {
        return "(LARP_ARTIFACT_LOG is not set: no journal tail)".to_owned();
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => return format!("(journal {} does not read: {e})", std::path::Path::new(&path).display()),
    };
    let strip = |line: &str| -> String {
        // The journal carries ANSI colouring from the layer's logger.
        let mut out = String::with_capacity(line.len());
        let mut escape = false;
        for c in line.chars() {
            if escape {
                if c.is_ascii_alphabetic() {
                    escape = false;
                }
                continue;
            }
            if c == '\u{1b}' {
                escape = true;
                continue;
            }
            out.push(c);
        }
        out
    };
    let all: Vec<&str> = text.lines().collect();
    let from = all.len().saturating_sub(lines);
    all[from..].iter().map(|l| strip(l)).collect::<Vec<_>>().join("\n")
}

/// The "here are the stripes" mark: the moment, the memory line, the last lines
/// of the journal, and a captured frame.
pub fn mark(what: &str) {
    let Some(dir) = folder() else { return };
    let frame = crate::queue::presented();
    let body = format!(
        "mark: {what}\ntime: {}\nframe: {frame}\nmemory: {}\naudit: {}\n\n--- last 300 journal lines ---\n{}\n",
        now_seconds(),
        crate::cardmem::summary_line(),
        crate::audit::summary(),
        journal_tail(300)
    );
    let name = format!("mark-{}.txt", now_seconds().replace('.', "-"));
    let path = dir.join(name);
    match std::fs::write(&path, body) {
        Ok(()) => tracing::info!(file = %path.display(), frame, "artifact: mark written"),
        Err(e) => tracing::warn!(file = %path.display(), "artifact: mark failed: {e}"),
    }
    crate::capture::key();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hitch row carries the moment, the length, the draws and the offset.
    #[test]
    fn a_hitch_row_carries_the_length_and_the_draws() {
        let dir = std::env::temp_dir().join("larp-artifacts-test-hitch");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        write_hitch_row(&dir, 240.0, 1234);
        write_hitch_row(&dir, 199.5, 77);
        let text = std::fs::read_to_string(dir.join("hitch.csv")).expect("hitch.csv");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "one row per hitch: {text}");
        assert!(lines[0].contains(",240.0,1234,"), "first row: {}", lines[0]);
        assert!(lines[1].contains(",199.5,77,"), "second row: {}", lines[1]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

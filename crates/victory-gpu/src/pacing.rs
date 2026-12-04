//! Frame pacing: how evenly frames reach the window, not only how many.
//!
//! An average of 15 fps can hide a frame of two seconds. Every host Present
//! that succeeds records the time since the one before; every
//! `VICTORY_PACING` seconds the presenting thread logs, over that window, the
//! median, P95 and P99 frame times, the 1% low (the fps of the slowest 1% of
//! frames, by their count), and the longest frame.
//!
//! `VICTORY_PACING=0` (the default) turns it off: no line and no allocation
//! on the presenting thread.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

struct State {
    last: Option<Instant>,
    /// When the current window began.
    began: Option<Instant>,
    /// Frame times of the current window, in microseconds.
    frames: Vec<u32>,
}

static STATE: Mutex<State> = Mutex::new(State { last: None, began: None, frames: Vec::new() });

/// Frames since the start.
static TOTAL: AtomicU64 = AtomicU64::new(0);
/// The longest frame since the start, in microseconds.
static LONGEST: AtomicU64 = AtomicU64::new(0);

/// Seconds between pacing lines; 0 (the default) is off.
fn period() -> u64 {
    static PERIOD: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *PERIOD.get_or_init(|| {
        std::env::var("VICTORY_PACING").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
    })
}

/// A frame reached the window: record the time since the one before, and log
/// the window that ended when `VICTORY_PACING` seconds have passed. The sort
/// runs here, outside the lock.
pub(crate) fn frame() {
    let secs = period();
    if secs == 0 {
        return;
    }
    let now = Instant::now();
    let (due, frames) = {
        let Ok(mut s) = STATE.lock() else { return };
        if let Some(last) = s.last.replace(now) {
            let us = now.duration_since(last).as_micros().min(u128::from(u32::MAX)) as u32;
            s.frames.push(us);
            TOTAL.fetch_add(1, Relaxed);
            LONGEST.fetch_max(u64::from(us), Relaxed);
        }
        let began = *s.began.get_or_insert(now);
        if began.elapsed() >= Duration::from_secs(secs) {
            s.began = Some(now);
            (true, std::mem::take(&mut s.frames))
        } else {
            (false, Vec::new())
        }
    };
    if !due {
        return;
    }
    let Some(s) = summarize(frames) else { return };
    tracing::info!(
        "frame pacing, last {secs} s: frame time median {:.1} ms, P95 {:.1} ms, P99 {:.1} ms, \
         1% low {:.1} fps, longest {:.1} ms; {} frames; since the start: {} frames, longest {:.1} ms \
         (VICTORY_PACING=0: off)",
        s.median_ms,
        s.p95_ms,
        s.p99_ms,
        s.low_1,
        s.max_ms,
        s.frames,
        TOTAL.load(Relaxed),
        LONGEST.load(Relaxed) as f64 / 1e3
    );
}

/// What a window of frame times says.
#[derive(Debug, PartialEq)]
pub(crate) struct Summary {
    pub frames: usize,
    pub low_1: f64,
    pub median_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

/// The fps of the slowest `share` of the frames: their count over their time.
fn low(sorted: &[u32], share: f64) -> f64 {
    let n = ((sorted.len() as f64 * share).ceil() as usize).clamp(1, sorted.len());
    let slow = &sorted[sorted.len() - n..];
    let us: u64 = slow.iter().map(|&t| u64::from(t)).sum();
    if us == 0 { 0.0 } else { n as f64 * 1e6 / us as f64 }
}

fn at(sorted: &[u32], q: f64) -> f64 {
    let i = ((sorted.len() as f64 * q).ceil() as usize).clamp(1, sorted.len()) - 1;
    f64::from(sorted[i]) / 1e3
}

pub(crate) fn summarize(mut frames: Vec<u32>) -> Option<Summary> {
    if frames.is_empty() {
        return None;
    }
    frames.sort_unstable();
    Some(Summary {
        frames: frames.len(),
        low_1: low(&frames, 0.01),
        median_ms: at(&frames, 0.5),
        p95_ms: at(&frames, 0.95),
        p99_ms: at(&frames, 0.99),
        max_ms: f64::from(*frames.last().unwrap()) / 1e3,
    })
}

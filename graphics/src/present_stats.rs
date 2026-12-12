//! Process-wide counters of the frames a compositor presented.
//!
//! A renderer calls [`record`] once per presented frame; an application
//! that wants to measure its rendering cost (frames per second, time spent
//! drawing, area redrawn) calls [`take`] now and then. Recording is a few
//! relaxed atomic additions, so it is always on.
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static FRAMES: AtomicU64 = AtomicU64::new(0);
static RENDER_NANOS: AtomicU64 = AtomicU64::new(0);
static RENDER_MAX_NANOS: AtomicU64 = AtomicU64::new(0);
static REDRAWN_PIXELS: AtomicU64 = AtomicU64::new(0);
static BLITS: AtomicU64 = AtomicU64::new(0);
static FULL: AtomicU64 = AtomicU64::new(0);

/// What happened to one presented frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct Frame {
    /// Time spent drawing the frame into its buffer (moving pixels and
    /// painting the damage), not counting the present itself.
    pub render: Duration,
    /// Physical pixels repainted.
    pub redrawn_pixels: u64,
    /// Scrolled layers whose pixels were moved instead of repainted.
    pub blits: u64,
    /// Whether the whole window was repainted.
    pub full: bool,
}

/// Counts one presented frame.
pub fn record(frame: Frame) {
    let nanos = u64::try_from(frame.render.as_nanos()).unwrap_or(u64::MAX);

    let _ = FRAMES.fetch_add(1, Ordering::Relaxed);
    let _ = RENDER_NANOS.fetch_add(nanos, Ordering::Relaxed);
    let _ = RENDER_MAX_NANOS.fetch_max(nanos, Ordering::Relaxed);
    let _ = REDRAWN_PIXELS.fetch_add(frame.redrawn_pixels, Ordering::Relaxed);
    let _ = BLITS.fetch_add(frame.blits, Ordering::Relaxed);

    if frame.full {
        let _ = FULL.fetch_add(1, Ordering::Relaxed);
    }
}

/// Totals since the last call to [`take`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Frames presented.
    pub frames: u64,
    /// Time spent drawing them.
    pub render: Duration,
    /// The slowest frame.
    pub render_max: Duration,
    /// Physical pixels repainted.
    pub redrawn_pixels: u64,
    /// Scrolled layers moved instead of repainted.
    pub blits: u64,
    /// Frames repainted whole.
    pub full: u64,
}

/// Returns the totals since the last call and starts counting again.
pub fn take() -> Snapshot {
    Snapshot {
        frames: FRAMES.swap(0, Ordering::Relaxed),
        render: Duration::from_nanos(RENDER_NANOS.swap(0, Ordering::Relaxed)),
        render_max: Duration::from_nanos(
            RENDER_MAX_NANOS.swap(0, Ordering::Relaxed),
        ),
        redrawn_pixels: REDRAWN_PIXELS.swap(0, Ordering::Relaxed),
        blits: BLITS.swap(0, Ordering::Relaxed),
        full: FULL.swap(0, Ordering::Relaxed),
    }
}

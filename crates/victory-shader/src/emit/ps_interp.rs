//! `VICTORY_PS_INTERP`: how a pixel shader declares the interpolation it
//! reads.
//!
//! `bary` (default, and also when the variable is unset) keeps today's
//! behaviour: a barycentric weight read declares `SV_Barycentrics`.
//! `attr` is the host that cannot support barycentrics (`Barycentrics
//! Supported=false`, Intel Arc): the flat (provoking-vertex) and plain
//! interpolation modes already avoid that element, and the cases that cannot
//! be expressed without it are counted here and logged by the caller, so
//! `bary` behaviour is preserved exactly and the size of the gap is known.
//!
//! The counters are process-wide and are drained by whoever logs them
//! (`victory-gpu`'s pipeline stage does, right after a shader translates).

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

pub const ENV: &str = "VICTORY_PS_INTERP";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Today's behaviour: barycentric weights come from `SV_Barycentrics`.
    Bary,
    /// Do not declare `SV_Barycentrics`; count what cannot be done without
    /// it instead.
    Attr,
}

thread_local! {
    /// A test hook: overrides [`ENV`] on this thread only, so tests that
    /// want the other mode do not race the ones that want this.
    static OVERRIDE: Cell<Option<Mode>> = const { Cell::new(None) };
}

/// The value of [`ENV`], parsed once per process.
pub fn mode() -> Mode {
    if let Some(m) = OVERRIDE.with(Cell::get) {
        return m;
    }
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var(ENV) {
        Ok(v) if v.eq_ignore_ascii_case("attr") => Mode::Attr,
        _ => Mode::Bary,
    })
}

pub fn attr() -> bool {
    mode() == Mode::Attr
}

/// Tests only (a thread-local override).
pub fn set_override(m: Option<Mode>) {
    OVERRIDE.with(|c| c.set(m));
}

static WEIGHT_READS: AtomicU64 = AtomicU64::new(0);
static PER_VERTEX_ROWS: AtomicU64 = AtomicU64::new(0);
static WEIGHTED: AtomicU64 = AtomicU64::new(0);

/// A read of a barycentric weight (i or j): only `SV_Barycentrics` yields
/// that value at this pixel, so the shader keeps that element.
pub fn fallback_weight() {
    WEIGHT_READS.fetch_add(1, Ordering::Relaxed);
}

/// An interpolation whose attribute row is read per vertex (`attributeAt
/// Vertex`): that too requires barycentrics.
pub fn fallback_per_vertex() {
    PER_VERTEX_ROWS.fetch_add(1, Ordering::Relaxed);
}

/// An interpolation whose i or j the program computes itself: the weights
/// come from the program, so the row is weighted by hand.
pub fn fallback_weighted() {
    WEIGHTED.fetch_add(1, Ordering::Relaxed);
}

/// What to log for the shader that just finished lowering, if anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    pub weight_reads: u64,
    pub per_vertex_rows: u64,
    pub weighted: u64,
}

impl Stats {
    pub fn total(&self) -> u64 {
        self.weight_reads + self.per_vertex_rows + self.weighted
    }
}

/// Take the counts accumulated so far, zeroing them.
pub fn take() -> Stats {
    Stats {
        weight_reads: WEIGHT_READS.swap(0, Ordering::Relaxed),
        per_vertex_rows: PER_VERTEX_ROWS.swap(0, Ordering::Relaxed),
        weighted: WEIGHTED.swap(0, Ordering::Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::{Mode, attr, fallback_weight, mode, set_override, take};

    #[test]
    fn the_override_selects_the_mode_and_counts_are_drained() {
        set_override(Some(Mode::Attr));
        assert!(attr());
        fallback_weight();
        let s = take();
        assert_eq!(s.weight_reads, 1);
        assert_eq!(take().total(), 0);
        set_override(Some(Mode::Bary));
        assert!(!attr());
        set_override(None);
        // Unset and any value but `attr` both mean today's behaviour.
        assert_eq!(mode(), Mode::Bary);
    }
}

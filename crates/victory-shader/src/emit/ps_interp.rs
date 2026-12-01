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
//! RUN61-1：除显式 `VICTORY_PS_INTERP` 外，翻译器还会被告知宿主能力
//! （`set_support`，由 `victory-gpu` 用 `caps.barycentrics` 调用）：
//! `false` → 自动 `attr`；`true` → 维持 `bary`。显式开关优先。
//!
//! The counters are process-wide and are drained by whoever logs them
//! (`victory-gpu`'s pipeline stage does, right after a shader translates).

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;

pub const ENV: &str = "VICTORY_PS_INTERP";

/// 宿主是否支持 `SV_Barycentrics`；由 `victory-gpu` 探测后写入。
static SUPPORT: AtomicBool = AtomicBool::new(true);

/// 告诉翻译器宿主能力（`caps.barycentrics`）。
pub fn set_support(v: bool) {
    SUPPORT.store(v, Ordering::Relaxed);
}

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

/// 显式开关（`VICTORY_PS_INTERP`）优先；未设时按宿主能力：不支持 → `attr`。
pub fn attr() -> bool {
    if let Some(m) = OVERRIDE.with(Cell::get) {
        return m == Mode::Attr;
    }
    match std::env::var(ENV) {
        Ok(v) if v.eq_ignore_ascii_case("attr") => true,
        Ok(_) => false,
        Err(_) => !SUPPORT.load(Ordering::Relaxed),
    }
}

/// `VICTORY_BARY_REBUILT=1`：启用 noperspective 重心权重重建（实验性，默认关）。
/// 需要 VS/mesh 与 **所有中间阶段**（rect geometry、mesh）都提供同名输出，
/// 否则签名链断裂会让驱动设备移除；覆盖不全时保持关闭。
thread_local! {
    /// Tests only: overrides the switch on this thread.
    static REBUILT: Cell<Option<bool>> = const { Cell::new(None) };
}
pub fn rebuilt_bary_enabled() -> bool {
    if let Some(v) = REBUILT.with(Cell::get) {
        return v;
    }
    std::env::var_os("VICTORY_BARY_REBUILT").is_some_and(|v| v == "1")
}

/// Tests only (a thread-local override).
pub fn set_rebuilt_override(v: Option<bool>) {
    REBUILT.with(|c| c.set(v));
}

/// 缓存键用：0=bary，1=显式 attr，2=因宿主不支持而 attr。
pub fn key_bit() -> u8 {
    if let Some(m) = OVERRIDE.with(Cell::get) {
        return if m == Mode::Attr { 1 } else { 0 };
    }
    match std::env::var(ENV) {
        Ok(v) if v.eq_ignore_ascii_case("attr") => 1,
        Ok(_) => 0,
        Err(_) if !SUPPORT.load(Ordering::Relaxed) => 2,
        Err(_) => 0,
    }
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

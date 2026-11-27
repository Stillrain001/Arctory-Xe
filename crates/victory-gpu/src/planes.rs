//! RUN56-8：两个 present 平面被谁写过的只读观测。
//!
//! 槽 0 = present 的第一层，槽 1 = 第二层（`second_plane` 找到的）。
//! 只在 windows 下生效；计数均为原子、日志限次，不改变执行顺序。

#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

    /// 两个槽的资源指针（0 = 未登记）。
    static SLOT: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
    /// 同槽的「主机副本」COM 指针（标题对象 != 主机副本，两者都要匹配）。
    static ALIAS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
    /// 计数矩阵：行=槽，列=事件（0 rt_set, 1 copy_src, 2 copy_dst,
    /// 3 region_dst, 4 tex_upload, 5 clear）。
    static COUNTS: [[AtomicU64; 6]; 2] = [
        [
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
        ],
        [
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
        ],
    ];
    /// 每个（槽,事件）只打前 3 条 info。
    static LOGGED: [[AtomicU32; 6]; 2] = [
        [const { AtomicU32::new(0) }; 6],
        [const { AtomicU32::new(0) }; 6],
    ];
    static DEFER_LOGGED: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

    /// 资源裸指针（统一入口，避免各处 trait 导入差异）。
    pub(crate) fn resource_ptr(
        t: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    ) -> usize {
        use windows::core::Interface as _;
        t.as_raw() as usize
    }

    pub(crate) const EVENTS: [&str; 6] =
        ["rt", "src", "dst", "region", "upload", "clear"];

    fn slot_of(ptr: usize) -> Option<usize> {
        if ptr == 0 {
            return None;
        }
        for i in 0..2 {
            if SLOT[i].load(Ordering::Relaxed) == ptr
                || ALIAS[i].load(Ordering::Relaxed) == ptr
            {
                return Some(i);
            }
        }
        None
    }

    /// 登记某槽的主机副本指针（与标题指针对应同一张纹理）。
    pub(crate) fn note_alias(slot: usize, host_ptr: usize) {
        if slot < 2 && host_ptr != 0 {
            ALIAS[slot].store(host_ptr, Ordering::Relaxed);
        }
    }

    /// 登记一次 present 的两个资源裸指针（只登记非 0；每槽首登打一条 info）。
    pub(crate) fn note_presented(first: usize, second: usize) {
        for (i, ptr) in [first, second].into_iter().enumerate() {
            if ptr == 0 {
                continue;
            }
            if SLOT[i]
                .compare_exchange(0, ptr, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                tracing::info!(slot = i, ptr = %format!("{ptr:#x}"), "plane slot");
            }
        }
    }

    /// 首次登记时补一条尺寸/格式（资源 desc 可读时）。
    pub(crate) fn plane_desc(slot: usize, w: u64, h: u32, fmt: i32) {
        if slot < 2 && SLOT[slot].load(Ordering::Relaxed) != 0 {
            static DESC_LOGGED: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
            if DESC_LOGGED[slot].fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::info!(slot, w, h, fmt, "plane desc");
            }
        }
    }

    /// 一次「写向平面」的事件。`what` 只是便于 grep 的标签。
    pub(crate) fn note_write(ptr: usize, event: usize, what: &str) {
        if event >= 6 {
            return;
        }
        let Some(slot) = slot_of(ptr) else {
            return;
        };
        COUNTS[slot][event].fetch_add(1, Ordering::Relaxed);
        if LOGGED[slot][event].fetch_add(1, Ordering::Relaxed) <= 3 {
            tracing::info!(
                slot,
                event = EVENTS[event],
                frame = crate::queue::presented(),
                what,
                "plane write"
            );
        }
    }

    /// `defer_texture` 命中某个槽时限次记录。
    pub(crate) fn note_defer(ptr: usize) {
        let Some(slot) = slot_of(ptr) else {
            return;
        };
        if DEFER_LOGGED[slot].fetch_add(1, Ordering::Relaxed) < 3 {
            tracing::info!(
                slot,
                frame = crate::queue::presented(),
                "plane staging deferred"
            );
        }
    }

    /// 每 512 帧一条汇总；`final` 为真时是最终汇总（如能被调用到）。
    pub(crate) fn report(frame: u64, final_report: bool) {
        if !final_report && frame % 512 != 0 {
            return;
        }
        let row = |slot: usize| {
            let c = &COUNTS[slot];
            format!(
                "rt={} src={} dst={} region={} upload={} clear={}",
                c[0].load(Ordering::Relaxed),
                c[1].load(Ordering::Relaxed),
                c[2].load(Ordering::Relaxed),
                c[3].load(Ordering::Relaxed),
                c[4].load(Ordering::Relaxed),
                c[5].load(Ordering::Relaxed),
            )
        };
        let ptrs = format!(
            "{:#x}/{:#x}",
            SLOT[0].load(Ordering::Relaxed),
            SLOT[1].load(Ordering::Relaxed)
        );
        tracing::info!(
            slot0 = %row(0),
            slot1 = %row(1),
            ptrs = %ptrs,
            final = final_report,
            frame,
            "plane writes"
        );
    }
}

#[cfg(windows)]
pub(crate) use imp::{
    note_alias, note_defer, note_presented, note_write, plane_desc, report, resource_ptr,
};

#[cfg(not(windows))]
mod empty {
    pub(crate) fn note_presented(_first: usize, _second: usize) {}
    pub(crate) fn note_alias(_slot: usize, _host_ptr: usize) {}
    pub(crate) fn plane_desc(_slot: usize, _w: u64, _h: u32, _fmt: i32) {}
    pub(crate) fn note_write(_ptr: usize, _event: usize, _what: &str) {}
    pub(crate) fn note_defer(_ptr: usize) {}
    pub(crate) fn report(_frame: u64, _final_report: bool) {}
}

#[cfg(not(windows))]
pub(crate) use empty::{note_defer, note_presented, note_write, plane_desc, report};

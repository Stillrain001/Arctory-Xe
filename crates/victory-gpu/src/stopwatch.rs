//! RUN56-9：「标题停止绘制」的窗口计数与停笔前后命令摘要（只读观测）。

#[cfg(windows)]
mod imp {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    /// 窗口/累计的事件列：0 draw、1 dispatch、2 copy、3 barrier、4 list、5 execute。
    static W: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
    static CUM_DRAWS: AtomicU64 = AtomicU64::new(0);
    static CUM_DISP: AtomicU64 = AtomicU64::new(0);
    /// 渲染目标绑定次数（额外计数，不在 6 列矩阵内）。
    static RT_W: AtomicU64 = AtomicU64::new(0);
    static RT_CUM: AtomicU64 = AtomicU64::new(0);
    static LAST_DRAW_FRAME: AtomicU64 = AtomicU64::new(0);
    static FIRST_DRAW_FRAME: AtomicU64 = AtomicU64::new(0);
    static STOPPED: AtomicBool = AtomicBool::new(false);
    static EMPTY_LOGGED: AtomicU64 = AtomicU64::new(0);
    static MAX_EMPTY_STREAK: AtomicU64 = AtomicU64::new(0);
    static CUR_EMPTY: AtomicU64 = AtomicU64::new(0);

    /// 最近若干次 execute 的摘要（环形）。
    pub(crate) struct Summary {
        pub frame: u64,
        pub lists: u32,
        pub work: Vec<u32>,
        pub draws: u64,
        pub disp: u64,
        pub rt: u64,
    }
    static RING: std::sync::Mutex<VecDeque<Summary>> = std::sync::Mutex::new(VecDeque::new());

    pub(crate) const KINDS: [&str; 6] = ["draw", "disp", "copy", "barrier", "list", "exec"];

    fn mark_draw() {
        let f = crate::queue::presented();
        LAST_DRAW_FRAME.fetch_max(f, Ordering::Relaxed);
        if FIRST_DRAW_FRAME.load(Ordering::Relaxed) == 0 {
            FIRST_DRAW_FRAME.store(f, Ordering::Relaxed);
        }
    }

    /// 累加某个事件（窗口 + 需要时的累计）。
    pub(crate) fn tick(kind: usize, n: u64) {
        if kind >= 6 {
            return;
        }
        W[kind].fetch_add(n, Ordering::Relaxed);
        match kind {
            0 => {
                CUM_DRAWS.fetch_add(n, Ordering::Relaxed);
                mark_draw();
            }
            1 => {
                CUM_DISP.fetch_add(n, Ordering::Relaxed);
                mark_draw();
            }
            _ => {}
        }
    }

    /// 一次渲染目标绑定（供 `bind_targets` 调用）。
    pub(crate) fn note_rt() {
        RT_W.fetch_add(1, Ordering::Relaxed);
        RT_CUM.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn last_draw_frame() -> u64 {
        LAST_DRAW_FRAME.load(Ordering::Relaxed)
    }

    /// RUN56-11：累计 draw 数（只读）。
    pub(crate) fn cum_draws() -> u64 {
        CUM_DRAWS.load(Ordering::Relaxed)
    }

    /// queue 的 execute()：提交面摘要。
    pub(crate) fn record_execute(frame: u64, lists: u32, work: Vec<u32>) {
        tick(5, 1);
        tick(4, u64::from(lists));
        let all_empty = work.iter().all(|&w| w == 0);
        for (i, &w) in work.iter().enumerate() {
            if w == 0 && EMPTY_LOGGED.fetch_add(1, Ordering::Relaxed) < 40 {
                tracing::info!(
                    frame,
                    lists,
                    index = i,
                    "empty list submitted"
                );
            }
        }
        if lists == 0 || all_empty {
            let cur = CUR_EMPTY.fetch_add(1, Ordering::Relaxed) + 1;
            MAX_EMPTY_STREAK.fetch_max(cur, Ordering::Relaxed);
        } else {
            CUR_EMPTY.store(0, Ordering::Relaxed);
        }
        let summary = Summary {
            frame,
            lists,
            work,
            draws: CUM_DRAWS.load(Ordering::Relaxed),
            disp: CUM_DISP.load(Ordering::Relaxed),
            rt: RT_CUM.load(Ordering::Relaxed),
        };
        let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
        ring.push_back(summary);
        while ring.len() > 8 {
            ring.pop_front();
        }
    }

    /// 每 64 帧一条窗口报告；并做停笔侦测（只报一次）。
    pub(crate) fn window_report(frame: u64) {
        if frame % 64 != 0 {
            return;
        }
        let wins: Vec<u64> = (0..6)
            .map(|k| W[k].swap(0, Ordering::Relaxed))
            .collect();
        let rt_win = RT_W.swap(0, Ordering::Relaxed);
        tracing::info!(
            win_draws = wins[0],
            win_disp = wins[1],
            win_copies = wins[2],
            win_barriers = wins[3],
            win_lists = wins[4],
            win_exec = wins[5],
            win_rt = rt_win,
            cum_draws = CUM_DRAWS.load(Ordering::Relaxed),
            cum_disp = CUM_DISP.load(Ordering::Relaxed),
            first_draw = FIRST_DRAW_FRAME.load(Ordering::Relaxed),
            max_empty_streak = MAX_EMPTY_STREAK.load(Ordering::Relaxed),
            "draw stopwatch"
        );

        let now = crate::queue::presented();
        let last = LAST_DRAW_FRAME.load(Ordering::Relaxed);
        if last != 0 && now >= last + 30 && !STOPPED.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                last = last,
                now = now,
                gap = now - last,
                first_draw = FIRST_DRAW_FRAME.load(Ordering::Relaxed),
                "title stopped drawing"
            );
            let ring = RING.lock().unwrap_or_else(|e| e.into_inner());
            for (i, s) in ring.iter().enumerate() {
                tracing::warn!(
                    index = i,
                    frame = s.frame,
                    lists = s.lists,
                    work = ?s.work,
                    cum_draws = s.draws,
                    cum_disp = s.disp,
                    cum_rt = s.rt,
                    "last executes"
                );
            }
        }
    }
}

#[cfg(windows)]
pub(crate) use imp::{
    cum_draws, last_draw_frame, note_rt, record_execute, tick, window_report,
};

#[cfg(not(windows))]
mod empty {
    pub(crate) fn tick(_kind: usize, _n: u64) {}
    pub(crate) fn note_rt() {}
    pub(crate) fn record_execute(_frame: u64, _lists: u32, _work: Vec<u32>) {}
    pub(crate) fn last_draw_frame() -> u64 {
        0
    }
    pub(crate) fn cum_draws() -> u64 {
        0
    }
    pub(crate) fn window_report(_frame: u64) {}
}

#[cfg(not(windows))]
pub(crate) use empty::{cum_draws, last_draw_frame, note_rt, record_execute, tick, window_report};

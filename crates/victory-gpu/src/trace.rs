//! RUN56-10：D3D12 调用环形追踪与首个失败记录（只读观测）。

#[cfg(windows)]
mod imp {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Mutex;

    static RING: Mutex<VecDeque<(u64, &'static str, u32)>> = Mutex::new(VecDeque::new());
    static DUMPED: AtomicBool = AtomicBool::new(false);
    static FAILED: AtomicBool = AtomicBool::new(false);
    static FIRST_EXEC: AtomicU64 = AtomicU64::new(0);

    fn frame() -> u64 {
        crate::queue::presented()
    }

    fn push(name: &'static str, arg: u32) {
        let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
        ring.push_back((frame(), name, arg));
        while ring.len() > 64 {
            ring.pop_front();
        }
    }

    pub(crate) fn note(name: &'static str) {
        push(name, 0);
    }

    pub(crate) fn note_arg(name: &'static str, arg: u32) {
        push(name, arg);
    }

    pub(crate) fn first_execute(frame: u64) {
        FIRST_EXEC.store(frame, Ordering::Relaxed);
    }

    pub(crate) fn first_exec_frame() -> u64 {
        FIRST_EXEC.load(Ordering::Relaxed)
    }

    /// 只打一次的整表转储。
    pub(crate) fn dump(why: &str) {
        if DUMPED.swap(true, Ordering::Relaxed) {
            return;
        }
        let ring = RING.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!(why, len = ring.len(), "call trace:");
        for (i, (f, name, arg)) in ring.iter().enumerate() {
            tracing::info!(index = i, frame = f, name, arg, "call trace:");
        }
    }

    /// 第一次失败：错误行 + 环形表 + 一次 backtrace。
    pub(crate) fn failed(name: &'static str, hr: i32, arg: u32) {
        if FAILED.swap(true, Ordering::Relaxed) {
            return;
        }
        let frame = frame();
        tracing::error!(
            name,
            hr = %format!("{hr:#x}"),
            arg,
            frame,
            "api failed"
        );
        dump("after api failure");
        let bt = std::backtrace::Backtrace::force_capture();
        tracing::error!(backtrace = %bt, "api backtrace");
    }
}

#[cfg(windows)]
pub(crate) use imp::{
    dump, failed, first_exec_frame, first_execute, note, note_arg,
};

#[cfg(not(windows))]
mod empty {
    pub(crate) fn note(_name: &'static str) {}
    pub(crate) fn note_arg(_name: &'static str, _arg: u32) {}
    pub(crate) fn first_execute(_frame: u64) {}
    pub(crate) fn first_exec_frame() -> u64 {
        0
    }
    pub(crate) fn failed(_name: &'static str, _hr: i32, _arg: u32) {}
    pub(crate) fn dump(_why: &str) {}
}

#[cfg(not(windows))]
pub(crate) use empty::{dump, failed, first_exec_frame, first_execute, note, note_arg};

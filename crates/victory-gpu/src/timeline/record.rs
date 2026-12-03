//! What is recorded, and when. Every event goes into one buffer made ahead:
//! writers reserve one slot each. The exporter closes admission and waits
//! for admitted writers before copying or reusing the event and stack buffers.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// What an event is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    /// A span of ours.
    Span,
    /// An instantaneous dependency observation; a is the correlation id.
    Point,
    /// A run of list calls: `a` calls, `b` ticks inside them.
    Calls,
    /// A wait on the object `a` (an address, or a handle's value); `b`: the
    /// value of the host's fence it stands for (0: none, [`COPY_QUEUE`]).
    Wait,
    /// The object `a` is signalled or released.
    Wake,
    /// A call of the kernel's that took long; `a` its bytes.
    Kernel,
    /// Lists went to the card: `a` the value signalled behind them, `b` the
    /// place of their timestamps plus one.
    Sent,
    /// A present came back: a frame ends.
    Frame,
    /// The title is told something: `b` is stored at `a` (a fence, or what
    /// a list writes when it has run).
    Told,
    /// The title asked a fence (`a`) for its value and got `b`, again and
    /// again from the beginning to the end.
    Poll,
    /// Where a thread of the title's was: `a` the instruction, the stack
    /// what on its stack may be return addresses.
    Sample,
}

/// The `b` of a wait for the card's copy queue.
pub(super) const COPY_QUEUE: u64 = u64::MAX;

#[derive(Clone, Copy, Debug)]
pub(super) struct Event {
    pub(super) t0: u64,
    pub(super) t1: u64,
    pub(super) a: u64,
    pub(super) b: u64,
    pub(super) name: &'static str,
    pub(super) thread: u32,
    /// Its place among the stacks, plus one (0: none).
    pub(super) stack: u32,
    pub(super) cpu: u16,
    pub(super) kind: Kind,
    pub(super) context: super::correlation::Context,
    pub(super) observer: u64,
}

struct Slot {
    event: std::cell::UnsafeCell<std::mem::MaybeUninit<Event>>,
    written: AtomicBool,
}

/// Events kept, and stacks.
const EVENTS: usize = 1 << 20;
const STACKS: usize = 1 << 16;
/// Return addresses of a stack.
pub(super) const DEPTH: usize = 14;

static WRITERS: AtomicUsize = AtomicUsize::new(0);
static WINDOW_START: AtomicU64 = AtomicU64::new(0);
struct Writing(u64);
impl Drop for Writing {
    fn drop(&mut self) { WRITERS.fetch_sub(1, Ordering::SeqCst); }
}

#[cfg(test)]
pub(super) static TEST_RECORDING: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) fn with_test_recording<R>(run: impl FnOnce() -> R) -> R {
    let _only = TEST_RECORDING.lock().unwrap_or_else(|e| e.into_inner());
    struct Close;
    impl Drop for Close {
        fn drop(&mut self) {
            if on() { end(); }
        }
    }
    assert!(make_room());
    begin();
    let _close = Close;
    run()
}

static ON: AtomicBool = AtomicBool::new(false);
static SLOTS: AtomicPtr<Slot> = AtomicPtr::new(std::ptr::null_mut());
static NEXT: AtomicUsize = AtomicUsize::new(0);
static STACK: AtomicPtr<[usize; DEPTH]> = AtomicPtr::new(std::ptr::null_mut());
static NEXT_STACK: AtomicUsize = AtomicUsize::new(0);

/// [`ticks`] per second.
pub(super) use crate::diagnostics::qpc_frequency as frequency;
pub(crate) use crate::diagnostics::qpc as ticks;

fn scale(value: u128, multiplier: u64, divisor: u64) -> u64 {
    let scaled = value.saturating_mul(u128::from(multiplier)) / u128::from(divisor);
    u64::try_from(scaled).unwrap_or(u64::MAX)
}

pub(super) fn micros(ticks: u64) -> u64 {
    scale(u128::from(ticks), 1_000_000, frequency())
}

/// Whether events are recorded now.
#[inline(always)]
pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

pub(super) fn thread() -> u32 {
    thread_local!(static ID: Cell<u32> = const { Cell::new(0) });
    ID.with(|id| {
        if id.get() == 0 {
            // SAFETY: a plain query.
            id.set(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() });
        }
        id.get()
    })
}

/// Records an event of this thread.
pub(super) fn put(kind: Kind, name: &'static str, t: (u64, u64), a: u64, b: u64) {
    put_of(thread(), kind, name, t, a, b, None);
}

/// Records an event of `thread`.
fn put_of(thread: u32, kind: Kind, name: &'static str, (t0, t1): (u64, u64), a: u64, b: u64, frames: Option<&[usize; DEPTH]>) {
    put_in(thread, kind, name, (t0, t1), a, b, frames, None);
}

pub(super) fn window() -> u64 {
    WINDOW_START.load(Ordering::Acquire)
}

pub(super) fn point_in(window: u64, name: &'static str, at: u64, a: u64, b: u64) -> bool {
    put_in(thread(), Kind::Point, name, (at, at), a, b, None, Some(window))
}

fn admit(t0: u64, expected_window: Option<u64>) -> Option<Writing> {
    if !on() { return None; }
    WRITERS.fetch_add(1, Ordering::SeqCst);
    // Close either sees this writer's reservation, or this writer sees
    // the closed window. A parked producer may also wake in a later window.
    let active = ON.load(Ordering::SeqCst);
    let window = window();
    let writing = Writing(window);
    (active && t0 >= window && expected_window.is_none_or(|expected| expected == window)).then_some(writing)
}

fn put_in(
    thread: u32, kind: Kind, name: &'static str, (t0, t1): (u64, u64), a: u64, b: u64,
    frames: Option<&[usize; DEPTH]>, expected_window: Option<u64>,
) -> bool {
    let Some(writing) = admit(t0, expected_window) else { return false; };
    let slots = SLOTS.load(Ordering::Acquire);
    if slots.is_null() {
        return false;
    }
    let at = NEXT.fetch_add(1, Ordering::Relaxed);
    if at >= EVENTS {
        return false;
    }
    // SAFETY: a plain query.
    let cpu = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessorNumber() } as u16;
    let stack = frames.map_or(0, |frames| keep(*frames));
    let event = Event { t0, t1, a, b, name, thread, stack, cpu, kind,
        context: if matches!(kind, Kind::Calls | Kind::Poll | Kind::Sample) { Default::default() } else { super::correlation::scoped(writing.0) },
        observer: crate::frame::current(),
    };
    // SAFETY: within the buffer, and this place was given to this call alone.
    unsafe {
        let slot = &*slots.add(at);
        (*slot.event.get()).write(event);
        slot.written.store(true, Ordering::Release);
    }
    true
}

/// Copied into the window only after writer admission.
fn stack() -> [usize; DEPTH] {
    let mut frames = [0usize; DEPTH];
    // SAFETY: room for DEPTH return addresses.
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            1, DEPTH as u32, frames.as_mut_ptr().cast(), std::ptr::null_mut(),
        );
    }
    frames
}

/// Shorter spans of ours are not kept (microseconds).
const SHORTEST: u64 = 5;
/// The stack of a wait or a list call this long is kept (microseconds).
const DEEP: u64 = 50;

/// A span of ours: from where it is made until it is dropped.
pub struct Span {
    name: &'static str,
    /// When it began (0: nothing is recorded).
    began: u64,
}

/// A span named `name`.
#[inline(always)]
pub fn span(name: &'static str) -> Span {
    Span {
        name,
        began: if on() { ticks() } else { 0 },
    }
}

impl Span {
    /// The span ends here and another begins.
    #[inline(always)]
    pub fn next(&mut self, name: &'static str) {
        self.close();
        (self.name, self.began) = (name, if on() { ticks() } else { 0 });
    }

    /// The span ends here.
    #[inline(always)]
    pub fn end(self) {}

    fn close(&mut self) {
        let began = std::mem::take(&mut self.began);
        if began != 0 {
            let now = ticks();
            if micros(now - began) >= SHORTEST {
                put(Kind::Span, self.name, (began, now), 0, 0);
            }
        }
    }
}

impl Drop for Span {
    #[inline(always)]
    fn drop(&mut self) {
        if self.began != 0 {
            self.close();
        }
    }
}

/// List calls closer than this (microseconds) are one event.
const RUN_GAP: u64 = 10;

/// A list call of the title's that took `took` has returned.
pub(crate) fn called(took: std::time::Duration) {
    if !on() {
        return;
    }
    let inside = scale(took.as_nanos(), frequency(), 1_000_000_000);
    let t1 = ticks();
    let t0 = t1.saturating_sub(inside);
    let window = window();
    thread_local! {
        /// The run under way: from, to, calls, ticks inside them.
        static RUN: Cell<(u64, u64, u64, u64)> = const { Cell::new((0, 0, 0, 0)) };
    }
    RUN.with(|run| {
        let (from, to, calls, sum) = run.get();
        if calls > 0 && from >= window && micros(t0.saturating_sub(to)) < RUN_GAP {
            run.set((from, t1, calls.saturating_add(1), sum.saturating_add(inside)));
            return;
        }
        if calls > 0 {
            put(Kind::Calls, "list calls", (from, to), calls, sum);
        }
        run.set((t0, t1, 1, inside));
    });
    if micros(inside) >= DEEP {
        put_of(thread(), Kind::Span, "a long list call", (t0, t1), 0, 0, Some(&stack()));
    }
}

thread_local! {
    /// What the wait this thread makes now stands for ([`card_wait`]).
    static CARD: Cell<u64> = const { Cell::new(0) };
}

/// While it lives, this thread's waits are for the card.
pub(crate) struct CardWait(());

/// This thread's waits are for the card to reach `fence` (`None`: for its
/// copy queue) until what comes back is dropped.
pub(crate) fn card_wait(fence: Option<u64>) -> CardWait {
    CARD.with(|c| c.set(fence.unwrap_or(COPY_QUEUE)));
    CardWait(())
}

impl Drop for CardWait {
    fn drop(&mut self) {
        CARD.with(|c| c.set(0));
    }
}

/// This thread waited on `object` with `name` since `t0`.
pub(super) fn waited(name: &'static str, object: u64, t0: u64) {
    let t1 = ticks();
    let us = micros(t1 - t0);
    if us >= 2 {
        let frames = (us >= DEEP).then(stack);
        put_of(thread(), Kind::Wait, name, (t0, t1), object, CARD.with(Cell::get), frames.as_ref());
    }
}

/// `object` is about to be signalled.
pub(super) fn woken(name: &'static str, object: u64) {
    let t = ticks();
    put(Kind::Wake, name, (t, t), object, 0);
}

/// A call of the kernel's on `bytes` began at `t0`.
pub(super) fn kernel(name: &'static str, bytes: u64, t0: u64) {
    let t1 = ticks();
    if micros(t1 - t0) >= 20 {
        put(Kind::Kernel, name, (t0, t1), bytes, 0);
    }
}

/// Lists went to the card between `t0` ([`ticks`]) and now, the value
/// `fence` signalled behind them, with the timestamps at `stamp`;
/// `compute`: a submission of a compute queue of the title's ([`COMPUTE`]).
pub(crate) fn sent(t0: u64, fence: u64, stamp: Option<usize>, compute: bool, signal: Option<crate::diagnostics::EventId>) {
    if on() {
        if let (Some(slot), Some(signal)) = (stamp, signal) {
            super::correlation::mark("GpuBracketSignal", slot as u64 + 1, signal.get());
        }
        let b = stamp.map_or(0, |s| s as u64 + 1) | if compute { COMPUTE } else { 0 };
        put(Kind::Sent, "ExecuteCommandLists", (t0, ticks()), fence, b);
    }
}

/// The bit of a sent event's second word (the timestamps' place plus one)
/// that says it was a submission of a compute queue of the title's.
pub(super) const COMPUTE: u64 = 1 << 63;

/// `value` is being stored at `at`, where the title looks for it.
#[inline(always)]
pub(crate) fn told(name: &'static str, at: usize, value: u64) {
    if on() {
        let t = ticks();
        put(Kind::Told, name, (t, t), at as u64, value);
    }
}

/// The title asked the fence at `at` for its value, which is `value`.
#[inline(always)]
pub(crate) fn polled(at: usize, value: u64) {
    if !on() {
        return;
    }
    thread_local! {
        /// The same answer, again and again: fence, value, from, to.
        static SAME: Cell<(usize, u64, u64, u64)> = const { Cell::new((0, 0, 0, 0)) };
    }
    let t = ticks();
    let window = window();
    SAME.with(|same| {
        let (fence, was, from, to) = same.get();
        if from >= window && (fence, was) == (at, value) && micros(t.saturating_sub(to)) < 1000 {
            same.set((at, value, from, t));
            return;
        }
        if fence != 0 && micros(to.saturating_sub(from)) >= 100 {
            put(Kind::Poll, "asks a fence", (from, to), fence as u64, was);
        }
        same.set((at, value, t, t));
    });
}

/// Threads of the title's that submit or present.
static TITLES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

/// This thread is one of the title's that submit: what it does is sampled.
#[inline(always)]
pub(crate) fn title_thread() {
    if !on() {
        return;
    }
    let id = thread();
    for place in &TITLES {
        match place.load(Ordering::Relaxed) {
            there if there == id => return,
            0 if place.compare_exchange(0, id, Ordering::Relaxed, Ordering::Relaxed).is_ok() => return,
            _ => {}
        }
    }
}

/// Looks every quarter of a millisecond where the title's submitting threads
/// are, while the recording goes on: what they do outside our calls (a loop
/// on a value in memory has no event of its own).
fn sample(window: u64) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME,
    };
    /// `GetThreadContext` wants a 16-byte aligned context.
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    let mut open: Vec<(u32, *mut std::ffi::c_void)> = Vec::new();
    while on() && self::window() == window {
        for place in &TITLES {
            let id = place.load(Ordering::Relaxed);
            if id == 0 {
                continue;
            }
            let thread = match open.iter().find(|o| o.0 == id) {
                Some(o) => o.1,
                None => {
                    // SAFETY: a thread of our own process.
                    let handle = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, id) };
                    open.push((id, handle));
                    handle
                }
            };
            if thread.is_null() {
                continue;
            }
            let mut words = [0usize; 64];
            // SAFETY: zeroed is a valid CONTEXT; the thread is another one of
            // this process and runs on before anything here allocates or
            // locks; its stack is read from its pointer to the end of that
            // page alone.
            let at = unsafe {
                let mut context = Aligned(std::mem::zeroed());
                context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
                if SuspendThread(thread) == u32::MAX {
                    continue;
                }
                let known = GetThreadContext(thread, &mut context.0) != 0;
                if known {
                    let sp = context.0.Rsp as usize & !7;
                    let n = ((sp | 0xfff) + 1 - sp) / 8;
                    for (i, word) in words.iter_mut().enumerate().take(n) {
                        *word = (sp as *const usize).add(i).read_volatile();
                    }
                }
                ResumeThread(thread);
                if known { context.0.Rip as usize } else { 0 }
            };
            let t = ticks();
            // What lies near the instruction may be a return address; where
            // the instruction is the system's, all of it may tell something.
            let mut frames = [0usize; DEPTH];
            let near = words.iter().copied().filter(|w| *w != 0 && (at >> 40 == 0x7f || w.abs_diff(at) < 0x1000_0000));
            for (frame, word) in frames.iter_mut().zip(near) {
                *frame = word;
            }
            put_in(id, Kind::Sample, "a sample", (t, t), at as u64, 0, Some(&frames), Some(window));
        }
        let until = ticks() + frequency() / 4000;
        while ticks() < until {
            std::hint::spin_loop();
        }
    }
    for (_, handle) in open {
        // SAFETY: opened above.
        unsafe { CloseHandle(handle) };
    }
}

/// `frames` among the stacks: its place, plus one.
fn keep(frames: [usize; DEPTH]) -> u32 {
    let stacks = STACK.load(Ordering::Acquire);
    let at = NEXT_STACK.fetch_add(1, Ordering::Relaxed);
    if stacks.is_null() || at >= STACKS {
        return 0;
    }
    // SAFETY: the place was given to this call alone.
    unsafe { stacks.add(at).write(frames) };
    at as u32 + 1
}

/// What was asked for.
struct Asked {
    file: std::path::PathBuf,
    /// Seconds after which a recording begins, for each.
    after: Vec<f64>,
    frames: u64,
    /// Seconds without a present after which what was recorded is written
    /// all the same (0: never).
    stall: f64,
    started: std::time::Instant,
}

/// `<from s>[+<from s>..],<frames>,<file>`, or a file alone.
fn parse(text: &str) -> (Option<(Vec<f64>, u64)>, &str) {
    let mut parts = text.splitn(3, ',');
    let three = (parts.next(), parts.next(), parts.next());
    if let (Some(from), Some(frames), Some(file)) = three
        && let Ok(from) = from.split('+').map(|f| f.trim().parse::<f64>()).collect::<Result<Vec<f64>, _>>()
        && let Ok(frames) = frames.trim().parse::<u64>()
    {
        return (Some((from, frames)), file);
    }
    (None, text)
}

/// The variables, read once (before the title runs: its imports are bound
/// by them).
fn asked() -> Option<&'static Asked> {
    static ASKED: OnceLock<Option<Asked>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            let file = std::env::var_os("VICTORY_TIMELINE").filter(|v| !v.is_empty())?;
            let number = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<f64>().ok());
            let text = file.to_string_lossy();
            let (when, file) = parse(&text);
            let (after, frames) = when.unwrap_or_else(|| {
                (
                    vec![number("VICTORY_TIMELINE_AT").unwrap_or(60.0)],
                    number("VICTORY_TIMELINE_FRAMES").map_or(3, |n| n as u64),
                )
            });
            Some(Asked {
                file: file.into(),
                after,
                frames: frames.clamp(1, 60),
                stall: number("VICTORY_TIMELINE_STALL").unwrap_or(10.0).max(0.0),
                started: std::time::Instant::now(),
            })
        })
        .as_ref()
}

/// Whether a timeline was asked for.
pub(super) fn wanted() -> bool {
    asked().is_some()
}

/// Where the recording is.
struct Stage {
    ready: bool,
    began: bool,
    frames: u64,
    /// Recordings made, and whether one is being written.
    made: usize,
    writing: bool,
    before: Option<super::report::Threads>,
}

static STAGE: Mutex<Stage> = Mutex::new(Stage {
    ready: false,
    began: false,
    frames: 0,
    made: 0,
    writing: false,
    before: None,
});

/// When the last present came back ([`ticks`]).
static LAST_PRESENT: AtomicU64 = AtomicU64::new(0);

/// The title's present came back.
pub(crate) fn presented() {
    let Some(asked) = asked() else {
        return;
    };
    LAST_PRESENT.store(ticks(), Ordering::Relaxed);
    let mut stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(&after) = asked.after.get(stage.made) else {
        return;
    };
    if stage.writing || asked.started.elapsed().as_secs_f64() < after {
        return;
    }
    if !stage.ready {
        // The buffers, the card's lists and the threads' clocks take a
        // while: the recording begins two frames later.
        if !make_room() {
            tracing::warn!("the timeline could not allocate its event buffer");
            stage.made = asked.after.len();
            return;
        }
        stage.ready = true;
        crate::host::timeline_ready();
        return;
    }
    if !stage.began {
        stage.began = true;
        stage.before = Some(super::report::Threads::now());
        tracing::info!(file = %asked.file.display(), frames = asked.frames, "the timeline begins (VICTORY_TIMELINE)");
        begin();
        let window = window();
        if crate::asked_for!("VICTORY_TIMELINE_SAMPLE")
            && std::thread::Builder::new().name("victory-sample".into()).spawn(move || sample(window)).is_err()
        {
            tracing::warn!("the timeline is without samples of the title's threads");
        }
        start_memory_watcher();
        if asked.stall > 0.0
            && std::thread::Builder::new().name("victory-stall".into()).spawn(move || watch(window)).is_err()
        {
            tracing::warn!("a hang will not write the timeline");
        }
        frame();
        return;
    }
    frame();
    stage.frames += 1;
    if stage.frames < asked.frames {
        return;
    }
    write(asked, stage, after, "");
}

/// Sample on the watcher and stamp the observations at return.
fn system_memory(window: u64) {
    let mark = |name, a, b| point_in(window, name, ticks(), a, b);
    use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
    let process = crate::compilemem::process_memory();
    if process.private != 0 || process.working != 0 {
        mark("ProcessMemoryBytes", process.private, process.working);
    }
    let mut m = PERFORMANCE_INFORMATION::default();
    // SAFETY: a writable structure and its exact size.
    if unsafe { K32GetPerformanceInfo(&mut m, size_of::<PERFORMANCE_INFORMATION>() as u32) } != 0 {
        let bytes = |pages: usize| (pages as u64).saturating_mul(m.PageSize as u64);
        mark("SystemCommitBytes", bytes(m.CommitTotal), bytes(m.CommitLimit));
        mark("AvailablePhysicalBytes", bytes(m.PhysicalAvailable), 0);
    }
    if let Some([local, shared]) = crate::host::made_host().and_then(|h| h.video_memory_groups()) {
        mark("GpuLocalBytes", local[1], local[0]);
        mark("GpuNonlocalBytes", shared[1], shared[0]);
    }
}

/// Sharing a watcher across capture windows keeps a blocked DXGI query from
/// delaying stall export or accumulating sampling threads.
fn start_memory_watcher() {
    static THREAD: OnceLock<Option<std::thread::Thread>> = OnceLock::new();
    let worker = THREAD.get_or_init(|| {
        match std::thread::Builder::new().name("victory-timeline-memory".into()).spawn(|| {
            loop {
                while !on() { std::thread::park(); }
                system_memory(window());
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }) {
            Ok(worker) => Some(worker.thread().clone()),
            Err(error) => {
                tracing::warn!(%error, "the timeline is without memory samples");
                None
            }
        }
    });
    if let Some(worker) = worker { worker.unpark(); }
}

/// Export a stalled window independently of resource queries.
fn watch(window: u64) {
    let Some(asked) = asked() else {
        return;
    };
    let most = (asked.stall * frequency() as f64) as u64;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
        if !stage.began || stage.writing || WINDOW_START.load(Ordering::Acquire) != window {
            return;
        }
        let waited = ticks().saturating_sub(LAST_PRESENT.load(Ordering::Relaxed));
        if most == 0 || waited < most {
            continue;
        }
        let Some(&after) = asked.after.get(stage.made) else {
            return;
        };
        tracing::warn!(seconds = asked.stall, frames = stage.frames, "no present: the timeline is written as it stands");
        write(asked, stage, after, "stall.");
        return;
    }
}

/// The recording ends and is written, on a thread of its own; `mark` goes
/// ahead of the file's extension.
fn write(asked: &Asked, mut stage: std::sync::MutexGuard<'_, Stage>, after: f64, mark: &str) {
    stage.writing = true;
    let before = stage.before.take().unwrap_or_default();
    let kind = asked.file.extension().map_or("json".into(), |e| e.to_string_lossy().into_owned());
    // Several recordings: a file each.
    let file = match (asked.after.len(), mark) {
        (1, "") => asked.file.clone(),
        (1, _) => asked.file.with_extension(format!("{mark}{kind}")),
        _ => asked.file.with_extension(format!("{after:.0}.{mark}{kind}")),
    };
    drop(stage);
    let write = move || {
        let after = super::report::Threads::now();
        // The spans under way at the last present end first.
        std::thread::sleep(std::time::Duration::from_millis(250));
        let data = end();
        super::report::write(&file, data, &before, &after, crate::host::timeline_stamps());
        let mut stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
        (stage.began, stage.frames, stage.writing) = (false, 0, false);
        stage.made += 1;
    };
    if std::thread::Builder::new().name("victory-timeline".into()).spawn(write).is_err() {
        STAGE.lock().unwrap_or_else(|e| e.into_inner()).writing = false;
        tracing::warn!("no thread to write the timeline");
    }
}

/// A frame ends now.
pub(super) fn frame() {
    let t = ticks();
    put(Kind::Frame, "present", (t, t), 0, 0);
}

/// Makes the buffers (kept for good: a thread may be about to write).
pub(super) fn make_room() -> bool {
    if !SLOTS.load(Ordering::Acquire).is_null() {
        return true;
    }
    fn zeroed<T>(n: usize) -> *mut T {
        let layout = std::alloc::Layout::array::<T>(n).expect("a small number");
        // SAFETY: not of no size.
        unsafe { std::alloc::alloc_zeroed(layout) }.cast()
    }
    let slots = zeroed::<Slot>(EVENTS);
    if slots.is_null() { return false; }
    STACK.store(zeroed(STACKS), Ordering::Release);
    SLOTS.store(slots, Ordering::Release);
    true
}

/// Recording starts.
pub(super) fn begin() {
    WINDOW_START.store(ticks(), Ordering::Release);
    ON.store(true, Ordering::SeqCst);
}

/// What was recorded, in no order.
pub(super) struct Data {
    pub(super) events: Vec<Event>,
    pub(super) stacks: Vec<[usize; DEPTH]>,
    /// Events there was no room for.
    pub(super) lost: usize,
    pub(super) lost_stacks: usize,
}

/// Recording ends.
pub(super) fn end() -> Data {
    ON.store(false, Ordering::SeqCst);
    // An admitted writer owns both the event and any stack reservation.
    while WRITERS.load(Ordering::SeqCst) != 0 {
        std::thread::yield_now();
    }
    let taken = NEXT.load(Ordering::SeqCst);
    TITLES.iter().for_each(|t| t.store(0, Ordering::SeqCst));
    let slots = SLOTS.load(Ordering::Acquire);
    let mut events = Vec::with_capacity(taken.min(EVENTS));
    for at in 0..taken.min(EVENTS) {
        // SAFETY: within the buffer; a written place is never written again.
        unsafe {
            let slot = &*slots.add(at);
            if slot.written.load(Ordering::Acquire) {
                events.push((*slot.event.get()).assume_init());
                slot.written.store(false, Ordering::Release);
            }
        }
    }
    NEXT.store(0, Ordering::SeqCst);
    let reserved = NEXT_STACK.swap(0, Ordering::SeqCst);
    let stack = STACK.load(Ordering::Acquire);
    let stacks = if stack.is_null() {
        Vec::new()
    } else {
        // SAFETY: the admitted writers initialized every in-range stack
        // reservation before releasing admission.
        unsafe { std::slice::from_raw_parts(stack, reserved.min(STACKS)) }.to_vec()
    };
    let lost_stacks = reserved.saturating_sub(stacks.len());
    Data {
        events,
        stacks,
        lost: taken.saturating_sub(EVENTS),
        lost_stacks,
    }
}

/// Objects threads stand at now, by a hash of theirs: releases of a lock
/// nobody waits for are not recorded.
static STOOD_AT: [AtomicU32; 4096] = [const { AtomicU32::new(0) }; 4096];

fn place(object: u64) -> &'static AtomicU32 {
    &STOOD_AT[(object.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize]
}

/// This thread is about to wait for `object`, until what comes back is
/// dropped.
pub(super) fn standing(object: u64) -> Standing {
    place(object).fetch_add(1, Ordering::SeqCst);
    Standing(object)
}

/// See [`standing`].
pub(super) struct Standing(u64);

impl Drop for Standing {
    fn drop(&mut self) {
        place(self.0).fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether a thread may wait for `object`.
pub(super) fn stood_at(object: u64) -> bool {
    place(object).load(Ordering::SeqCst) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qpc_duration_scaling_uses_the_frequency_and_saturates_only_the_result() {
        assert_eq!(scale(10_000_000, 1_000_000, 10_000_000), 1_000_000);
        assert_eq!(scale(u128::from(u64::MAX), 1_000_000, 10_000_000), u64::MAX / 10);
        assert_eq!(scale(u128::from(u64::MAX) * 2, 1_000_000, 1), u64::MAX);
    }

    #[test]
    fn timeline_close_drains_admitted_writers_and_excludes_other_windows() {
        use std::sync::mpsc;
        with_test_recording(|| {
            let old = window();
            std::thread::scope(|threads| {
                let (admitted, have_writer) = mpsc::channel();
                let (release, wait_for_release) = mpsc::channel();
                let writer = threads.spawn(move || {
                    let _writer = admit(ticks(), Some(old)).unwrap();
                    admitted.send(()).unwrap();
                    wait_for_release.recv().unwrap();
                });
                have_writer.recv().unwrap();
                let export = threads.spawn(end);
                while on() { std::thread::yield_now(); }
                assert!(!export.is_finished());
                release.send(()).unwrap();
                writer.join().unwrap();
                export.join().unwrap();
            });

            begin();
            assert!(!point_in(old, "stale worker", ticks(), 1, 0));
            assert!(point_in(window(), "new worker", ticks(), 2, 0));
            let data = end();
            assert!(data.events.iter().any(|e| e.name == "new worker" && e.a == 2));
            assert!(!data.events.iter().any(|e| e.name == "stale worker"));
        });
    }

    #[test]
    fn timeline_publish_copies_each_producers_stacks_and_counts_capacity_losses() {
        with_test_recording(|| {
            std::thread::scope(|threads| {
                for producer in 1..=4 {
                    threads.spawn(move || {
                        let tid = thread();
                        for seq in 0..512 {
                            let at = ticks();
                            let frames = [producer; DEPTH];
                            put_of(tid, Kind::Point, "concurrent event", (at, at), producer as u64, seq, Some(&frames));
                        }
                    });
                }
            });
            for _ in 0..EVENTS {
                put(Kind::Point, "capacity event", (window(), window()), 0, 0);
            }
            let data = end();
            assert_eq!(data.events.len(), EVENTS);
            assert!(data.lost >= 2048);
            let mut seen = std::collections::BTreeSet::new();
            for e in data.events.iter().filter(|e| e.name == "concurrent event") {
                assert!(seen.insert((e.a, e.b)));
                assert_eq!(data.stacks[e.stack as usize - 1], [e.a as usize; DEPTH]);
            }
            assert_eq!(seen.len(), 2048);
        });
    }

    #[test]
    fn low_frequency_memory_observations_are_in_bytes_and_belong_to_the_watcher_window() {
        with_test_recording(|| {
            let old = window();
            let tid = std::thread::spawn(move || {
                system_memory(old);
                thread()
            }).join().unwrap();
            let data = end();
            let named = |name| data.events.iter().find(|e| e.thread == tid && e.name == name).unwrap();
            let process = named("ProcessMemoryBytes");
            let commit = named("SystemCommitBytes");
            let physical = named("AvailablePhysicalBytes");
            assert!(process.a != 0 && process.b != 0);
            assert!(commit.a != 0 && commit.a <= commit.b);
            assert!(physical.a > 0);
            for e in [process, commit, physical] {
                assert!(e.t0 >= old && e.t0 == e.t1);
                assert_eq!(e.context, Default::default());
            }

            begin();
            system_memory(old);
            assert!(!end().events.iter().any(|e| e.name == "SystemCommitBytes"));
        });
    }

    #[test]
    fn diagnostic_interval_end_cannot_escape_its_capture_window() {
        use crate::timeline::correlation::Interval;
        with_test_recording(|| {
            let _scope = crate::timeline::correlation::Context { logical: 8, ..Default::default() }.enter();
            let open = Interval::begin("old begin", "old end", 0);
            assert!(end().events.iter().any(|e| e.name == "old begin" && e.context.logical == 8));
            begin();
            open.finish(0);
            assert_eq!(crate::timeline::correlation::current(), Default::default());
            assert!(!end().events.iter().any(|e| e.name == "old end"));
        });
    }

    #[test]
    fn a_timeline_is_asked_for_by_seconds_frames_and_a_file() {
        assert_eq!(parse("120,20,D:/a.json"), (Some((vec![120.0], 20)), "D:/a.json"));
        assert_eq!(parse("120+130.5,20,D:/a,b.json"), (Some((vec![120.0, 130.5], 20)), "D:/a,b.json"));
        assert_eq!(parse("D:/a,1,2.json"), (None, "D:/a,1,2.json"));
        assert_eq!(parse("D:/a.json"), (None, "D:/a.json"));
    }
}

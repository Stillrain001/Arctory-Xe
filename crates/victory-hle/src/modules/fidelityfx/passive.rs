//! Observation-only FidelityFX entry points. Each issued thunk is permanently
//! bound to one original export, independent of the vendor-takeover wrappers.
use super::{Call, CREATE_UPSCALE, Create, CreateUpscale, DISPATCH_UPSCALE, Destroy, DispatchUpscale, Header, OK};
use std::ffi::c_void;
use std::mem::{MaybeUninit, size_of};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, AcqRel, Relaxed, Release}};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use windows_sys::Win32::{
    Foundation::{GetLastError, SetLastError},
    System::{
        Diagnostics::Debug::ReadProcessMemory,
        Memory::{
            MEM_COMMIT, MEM_IMAGE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_READONLY,
            PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
        },
        Threading::{GetCurrentProcess, GetCurrentThreadId},
    },
};

mod auto;
mod export;
pub use auto::Capture;

pub(super) fn auto_from_env() -> Option<Capture> {
    auto::from_env()
}
#[cfg(test)]
mod tests;

const TARGETS_PER_SOURCE: usize = 4;
const CAPACITY: usize = 256;
const DISPATCH_CAPACITY: usize = 64;
const CONTEXT_CAPACITY: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    Static,
    Dynamic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target {
    address: usize,
    provider: usize,
}

#[derive(Clone, Copy)]
struct CreateRaw {
    address: usize,
    next: usize,
    flags: u32,
    max_render: [u32; 2],
    max_output: [u32; 2],
    message: usize,
}

#[derive(Clone, Copy)]
struct Slot {
    guest_address: usize,
    description: [u32; 8],
    state: u32,
    resolution: victory_gpu::ffx_observation::Resolution,
}

#[derive(Clone, Copy)]
struct DispatchRaw {
    address: usize,
    next: usize,
    guest_list: usize,
    slots: [Slot; 7],
    jitter_bits: [u32; 2],
    motion_scale_bits: [u32; 2],
    render_size: [u32; 2],
    upscale_size: [u32; 2],
    enable_sharpening: u8,
    sharpness_bits: u32,
    frame_time_delta_bits: u32,
    pre_exposure_bits: u32,
    reset_history: u8,
    camera_near_bits: u32,
    camera_far_bits: u32,
    camera_fov_bits: u32,
    view_space_to_meters_bits: u32,
    flags: u32,
}

#[derive(Clone, Copy)]
enum EventKind {
    Create(Option<CreateRaw>),
    Dispatch(Option<DispatchRaw>),
    Destroy,
}

#[derive(Clone, Copy)]
struct Event {
    seq: u64,
    dispatch_ordinal: Option<u64>,
    entry_qpc: Option<u64>,
    return_qpc: Option<u64>,
    source: Source,
    provider: usize,
    thread_id: u32,
    context_slot: usize,
    desc: usize,
    memory: usize,
    handle: Option<usize>,
    generation: Option<u64>,
    result: u32,
    kind: EventKind,
}

#[derive(Clone, Copy)]
struct Active {
    provider: usize,
    handle: usize,
    generation: u64,
    closing: bool,
}

struct State {
    epoch: u64,
    active: Vec<Active>,
    events: Vec<Event>,
    dispatches: usize,
    lifecycle: usize,
}

struct Recorder {
    session: String,
    started_ms: u64,
    windows: Vec<auto::Window>,
    next_dispatch: AtomicU64,
    state: Mutex<State>,
    capacity: usize,
    next: AtomicU64,
    epoch: AtomicU64,
    dropped: AtomicU64,
    revision: AtomicU64,
    unobserved_lifecycle: AtomicBool,
}

impl Recorder {
    fn new(capacity: usize) -> Option<Self> {
        Self::with_windows(capacity, Vec::new())
    }

    fn with_windows(capacity: usize, windows: Vec<auto::Window>) -> Option<Self> {
        let mut active = Vec::new();
        let mut events = Vec::new();
        active.try_reserve_exact(CONTEXT_CAPACITY).ok()?;
        events.try_reserve_exact(capacity + auto::dispatch_capacity(&windows)).ok()?;
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        Some(Self {
            session: format!("ffx-{}-{started}", std::process::id()),
            started_ms: auto::now_ms(),
            windows,
            next_dispatch: AtomicU64::new(0),
            state: Mutex::new(State { epoch: 0, active, events, dispatches: 0, lifecycle: 0 }),
            capacity,
            next: AtomicU64::new(1),
            epoch: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            revision: AtomicU64::new(0),
            unobserved_lifecycle: AtomicBool::new(false),
        })
    }

    fn state(&self) -> Option<MutexGuard<'_, State>> {
        let mut state = self.state.try_lock().ok()?;
        let epoch = self.epoch.load(Acquire);
        if state.epoch != epoch {
            state.active.clear();
            state.epoch = epoch;
        }
        Some(state)
    }

    fn miss(&self, lifecycle: bool) {
        if lifecycle {
            // A missing state change can make an old handle appear live.
            // Invalidate previous associations even if the lock is busy.
            self.epoch.fetch_add(1, AcqRel);
        }
        self.dropped.fetch_add(1, Relaxed);
        self.changed();
    }

    fn changed(&self) {
        if !self.windows.is_empty() {
            self.revision.fetch_add(1, AcqRel);
        }
    }

    fn missed_route(&self, lifecycle: bool) {
        if lifecycle {
            // A caller may store this unwrapped address and change a context later.
            self.unobserved_lifecycle.store(true, Release);
        }
        self.miss(lifecycle);
    }

    fn publish(&self, state: &mut State, event: Event) {
        let decoded = matches!(event.kind, EventKind::Dispatch(Some(_)));
        let lifecycle = !matches!(event.kind, EventKind::Dispatch(_));
        let full = if self.windows.is_empty() {
            state.events.len() >= self.capacity || (decoded && state.dispatches >= DISPATCH_CAPACITY)
        } else {
            lifecycle && state.lifecycle >= self.capacity
        };
        if full {
            self.miss(false);
        } else {
            state.dispatches += usize::from(decoded);
            state.lifecycle += usize::from(lifecycle);
            state.events.push(event);
            self.changed();
        }
    }

    fn event(&self, target: Target, source: Source, context: *mut *mut c_void, kind: EventKind) -> Event {
        Event {
            seq: self.next.fetch_add(1, Relaxed),
            dispatch_ordinal: None,
            entry_qpc: qpc(),
            return_qpc: None,
            source,
            provider: target.provider,
            // SAFETY: this pure query is about the current thread.
            thread_id: unsafe { GetCurrentThreadId() },
            context_slot: context as usize,
            desc: 0,
            memory: 0,
            handle: None,
            generation: None,
            result: 0,
            kind,
        }
    }

    fn observe<T>(&self, lifecycle: bool, f: impl FnOnce() -> T) -> Option<T> {
        preserve_last_error(|| match catch_unwind(AssertUnwindSafe(f)) {
            Ok(value) => Some(value),
            Err(_) => {
                self.miss(lifecycle);
                None
            }
        })
    }

    fn finish_create(&self, mut event: Event, handle: Option<usize>) {
        let Some(mut state) = self.state() else {
            self.miss(event.result == OK);
            return;
        };
        event.handle = handle;
        if event.result == OK && !self.unobserved_lifecycle.load(Acquire) {
            if let Some(handle) = handle {
                let previous = state.active.iter().position(|a| (a.provider, a.handle) == (event.provider, handle));
                if let Some(index) = previous {
                    let previous = state.active.swap_remove(index);
                    if previous.generation > event.seq {
                        // Overlapping successful creates delivered the same handle
                        // out of sequence. Neither is a safe association now.
                        self.miss(false);
                        self.publish(&mut state, event);
                        return;
                    }
                }
                if state.active.len() < CONTEXT_CAPACITY {
                    state.active.push(Active {
                        provider: event.provider, handle, generation: event.seq, closing: false,
                    });
                    event.generation = Some(event.seq);
                } else {
                    self.miss(false);
                }
            } else {
                self.miss(true);
            }
        }
        self.publish(&mut state, event);
    }

    fn capture_handle(&self, event: &mut Event, context: *mut *mut c_void, destroying: bool) {
        event.handle = handle_at(context);
        let Some(handle) = event.handle else {
            if destroying && !context.is_null() {
                self.miss(true);
            }
            return;
        };
        let Some(mut state) = self.state() else {
            self.miss(destroying);
            return;
        };
        if self.unobserved_lifecycle.load(Acquire) {
            return;
        }
        let Some(index) = state.active.iter().position(|a| (a.provider, a.handle) == (event.provider, handle)) else {
            return;
        };
        let active = &mut state.active[index];
        if active.generation > event.seq || active.closing {
            if destroying {
                // Two overlapping destroys of one opaque handle are ambiguous.
                state.active.swap_remove(index);
            }
            return;
        }
        event.generation = Some(active.generation);
        if destroying {
            active.closing = true;
        }
    }

    fn finish_destroy(&self, event: Event) {
        let Some(mut state) = self.state() else {
            self.miss(true);
            return;
        };
        if let Some(index) = state.active.iter().position(|a|
            a.provider == event.provider && Some(a.handle) == event.handle
            && Some(a.generation) == event.generation && a.closing)
        {
            // Even on error, a raw return code cannot prove the context remains usable.
            state.active.swap_remove(index);
        }
        self.publish(&mut state, event);
    }

    unsafe fn create(&self, target: Target, source: Source, context: *mut *mut c_void, desc: *mut Header, memory: *const c_void) -> u32 {
        let event = self.observe(true, || {
            let mut event = self.event(target, source, context, EventKind::Create(None));
            event.kind = EventKind::Create(create_raw(desc));
            event.desc = desc as usize;
            event.memory = memory as usize;
            event
        });
        // SAFETY: the thunk bound the exact Create export and forwards the caller's pointers unchanged.
        let original: Create = unsafe { std::mem::transmute(target.address) };
        let result = unsafe { original(context, desc, memory) };
        let _ = self.observe(result == OK, || {
            if let Some(mut event) = event {
                event.result = result;
                event.return_qpc = qpc();
                let handle = if result == OK { handle_at(context) } else { None };
                self.finish_create(event, handle);
            }
        });
        result
    }

    fn seen_dispatches(&self) -> u64 {
        self.next_dispatch.load(Relaxed)
    }

    unsafe fn dispatch(&self, target: Target, source: Source, context: *mut *mut c_void, desc: *mut Header) -> u32 {
        let ordinal = self.next_dispatch.fetch_add(1, Relaxed) + 1;
        let window = self.windows.iter().find(|window| window.contains(ordinal));
        // SAFETY: this target was bound to Dispatch with the original C ABI.
        let original: Call = unsafe { std::mem::transmute(target.address) };
        let call = || {
            // SAFETY: forward the caller's unchanged arguments to the original.
            unsafe { original(context, desc) }
        };
        if window.is_none() && !self.windows.is_empty() {
            return victory_gpu::ffx_observation::observe(None, call).0;
        }
        let mut event = self.observe(false, || {
            if let Some(window) = window {
                window.enter();
                self.changed();
            }
            let mut event = self.event(target, source, context, EventKind::Dispatch(None));
            event.dispatch_ordinal = Some(ordinal);
            self.capture_handle(&mut event, context, false);
            event.kind = EventKind::Dispatch(dispatch_raw(desc));
            event.desc = desc as usize;
            event
        });
        let raw = event.as_mut().and_then(|event| match &mut event.kind {
            EventKind::Dispatch(raw) => raw.as_mut(),
            _ => None,
        });
        let guests = raw.as_ref().map(|raw| raw.slots.map(|slot| slot.guest_address));
        let (result, resolutions) = victory_gpu::ffx_observation::observe(guests, call);
        if let Some(raw) = raw {
            for (slot, resolution) in raw.slots.iter_mut().zip(resolutions) {
                slot.resolution = resolution;
            }
        }
        let _ = self.observe(false, || {
            if let Some(mut event) = event {
                event.result = result;
                event.return_qpc = qpc();
                if let Some(mut state) = self.state() {
                    self.publish(&mut state, event);
                } else {
                    self.miss(false);
                }
            }
        });
        if let Some(window) = window {
            preserve_last_error(|| window.leave());
            self.changed();
        }
        result
    }

    unsafe fn destroy(&self, target: Target, source: Source, context: *mut *mut c_void, memory: *const c_void) -> u32 {
        let event = self.observe(true, || {
            let mut event = self.event(target, source, context, EventKind::Destroy);
            event.memory = memory as usize;
            self.capture_handle(&mut event, context, true);
            event
        });
        // SAFETY: the thunk bound the exact Destroy export and forwards the caller's pointers unchanged.
        let original: Destroy = unsafe { std::mem::transmute(target.address) };
        let result = unsafe { original(context, memory) };
        let _ = self.observe(true, || {
            if let Some(mut event) = event {
                event.result = result;
                event.return_qpc = qpc();
                self.finish_destroy(event);
            }
        });
        result
    }

    fn manual_snapshot_info(&self) -> Option<auto::SnapshotInfo> {
        self.windows.first().map(|window| auto::SnapshotInfo {
            progress: window.progress(None),
            session_started_ms: self.started_ms,
            snapshot_ms: auto::now_ms(),
            sequence: 0,
            seen_dispatch_ordinal: self.seen_dispatches(),
            capture_closed_ms: None,
        })
    }

    fn snapshot(&self) -> Option<(u64, Vec<Event>)> {
        let state = self.state()?;
        let mut records = Vec::new();
        records.try_reserve_exact(state.events.len()).ok()?;
        records.extend_from_slice(&state.events);
        Some((self.dropped.load(Relaxed), records))
    }
}

fn qpc() -> Option<u64> {
    #[cfg(feature = "diagnostics")]
    { Some(victory_gpu::diagnostics::Timestamp::now().ticks()) }
    #[cfg(not(feature = "diagnostics"))]
    { None }
}

// Error state is saved only around observer work, never over the original call.
fn preserve_last_error<T>(f: impl FnOnce() -> T) -> T {
    struct Saved(u32);
    impl Drop for Saved {
        fn drop(&mut self) {
            // SAFETY: always restored on the querying thread.
            unsafe { SetLastError(self.0) };
        }
    }
    // SAFETY: reads the current thread's Win32 state.
    let _saved = Saved(unsafe { GetLastError() });
    f()
}

fn mapping(address: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    if address == 0 {
        return None;
    }
    let mut info = MaybeUninit::<MEMORY_BASIC_INFORMATION>::zeroed();
    // SAFETY: VirtualQuery reads memory metadata into our writable structure.
    let size = unsafe { VirtualQuery(address as *const c_void, info.as_mut_ptr(), size_of::<MEMORY_BASIC_INFORMATION>()) };
    (size == size_of::<MEMORY_BASIC_INFORMATION>()).then(|| {
        // SAFETY: VirtualQuery returned the full structure.
        unsafe { info.assume_init() }
    })
}

/// Read only one committed readable non-guard mapping. Use a kernel copy so an
/// unreadable argument is an observation miss, not an observer-side AV.
///
/// SAFETY: T's fields accept every bit pattern. No Rust reference is formed
/// to the caller's memory. Call only with the known scalar FidelityFX layouts.
unsafe fn read<T: Copy>(address: usize) -> Option<T> {
    let info = mapping(address)?;
    let end = address.checked_add(size_of::<T>())?;
    if info.State != MEM_COMMIT
        || info.Protect & PAGE_GUARD != 0
        || !matches!(info.Protect & 0xff, PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
        || end > (info.BaseAddress as usize).checked_add(info.RegionSize)?
    {
        return None;
    }
    let mut value = MaybeUninit::<T>::uninit();
    let mut bytes = 0;
    // SAFETY: our destination has exactly this size; the OS validates the source.
    let copied = unsafe {
        ReadProcessMemory(GetCurrentProcess(), address as *const c_void, value.as_mut_ptr().cast(), size_of::<T>(), &mut bytes)
    };
    if copied == 0 || bytes != size_of::<T>() {
        return None;
    }
    // SAFETY: all bytes were copied and the caller ensures any bit pattern is valid.
    Some(unsafe { value.assume_init() })
}

fn handle_at(slot: *mut *mut c_void) -> Option<usize> {
    // SAFETY: the opaque handle is copied as an integer, never dereferenced.
    unsafe { read::<usize>(slot as usize) }.filter(|&handle| handle != 0)
}

fn find_raw(desc: *mut Header, kind: u64) -> Option<(usize, usize)> {
    let mut address = desc as usize;
    let mut visited = [0; 16];
    for index in 0..visited.len() {
        if address == 0 || visited[..index].contains(&address) {
            return None;
        }
        visited[index] = address;
        // SAFETY: Header holds only an integer and a raw pointer.
        let header = unsafe { read::<Header>(address) }?;
        if header.kind == kind {
            return Some((address, header.next as usize));
        }
        address = header.next as usize;
    }
    None
}

fn create_raw(desc: *mut Header) -> Option<CreateRaw> {
    let (address, next) = find_raw(desc, CREATE_UPSCALE)?;
    // SAFETY: the known layout holds integers and raw pointers.
    let raw = unsafe { read::<CreateUpscale>(address) }?;
    (raw.header.kind == CREATE_UPSCALE && raw.header.next as usize == next).then_some(CreateRaw {
        address, next, flags: raw.flags, max_render: raw.max_render, max_output: raw.max_output, message: raw.message,
    })
}

fn dispatch_raw(desc: *mut Header) -> Option<DispatchRaw> {
    let (address, next) = find_raw(desc, DISPATCH_UPSCALE)?;
    // SAFETY: the known layout holds integers, floats, raw pointers and byte flags.
    let raw = unsafe { read::<DispatchUpscale>(address) }?;
    (raw.header.kind == DISPATCH_UPSCALE && raw.header.next as usize == next).then_some(DispatchRaw {
        address,
        next,
        guest_list: raw.list as usize,
        slots: raw.resources.map(|slot| Slot {
            guest_address: slot.resource as usize,
            description: slot.description,
            state: slot.state,
            resolution: Default::default(),
        }),
        jitter_bits: raw.jitter.map(f32::to_bits),
        motion_scale_bits: raw.motion_scale.map(f32::to_bits),
        render_size: raw.render_size,
        upscale_size: raw.upscale_size,
        enable_sharpening: raw.enable_sharpening,
        sharpness_bits: raw.sharpness.to_bits(),
        frame_time_delta_bits: raw.frame_time_delta.to_bits(),
        pre_exposure_bits: raw.pre_exposure.to_bits(),
        reset_history: raw.reset,
        camera_near_bits: raw.camera_near.to_bits(),
        camera_far_bits: raw.camera_far.to_bits(),
        camera_fov_bits: raw.camera_fov_angle_vertical.to_bits(),
        view_space_to_meters_bits: raw.view_space_to_meters_factor.to_bits(),
        flags: raw.flags,
    })
}

static RUNTIME: OnceLock<Option<Arc<Recorder>>> = OnceLock::new();

pub(super) fn requested() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| preserve_last_error(|| std::env::var_os("VICTORY_FFX_OBSERVE").is_some_and(|v| v == "1")))
}

/// Each operation has its own target bank, partitioned by resolution source.
/// OnceLock entries cannot point an already issued thunk at another export.
static TARGETS: [[OnceLock<Target>; 2 * TARGETS_PER_SOURCE]; 3] =
    [const { [const { OnceLock::new() }; 2 * TARGETS_PER_SOURCE] }; 3];

fn attached<const OP: usize, const SLOT: usize>() -> (&'static Recorder, Target, Source) {
    // These are populated before this thunk's address leaves route_for.
    let recorder = RUNTIME.get().and_then(Option::as_deref).expect("passive thunk without recorder");
    let target = *TARGETS[OP][SLOT].get().expect("passive thunk without target");
    let source = if SLOT < TARGETS_PER_SOURCE { Source::Static } else { Source::Dynamic };
    (recorder, target, source)
}

unsafe extern "C" fn create<const SLOT: usize>(ctx: *mut *mut c_void, desc: *mut Header, memory: *const c_void) -> u32 {
    let (recorder, target, source) = attached::<0, SLOT>();
    // SAFETY: this slot was bound to a Create export.
    unsafe { recorder.create(target, source, ctx, desc, memory) }
}
unsafe extern "C" fn dispatch<const SLOT: usize>(ctx: *mut *mut c_void, desc: *mut Header) -> u32 {
    let (recorder, target, source) = attached::<1, SLOT>();
    // SAFETY: this slot was bound to a Dispatch export.
    unsafe { recorder.dispatch(target, source, ctx, desc) }
}
unsafe extern "C" fn destroy<const SLOT: usize>(ctx: *mut *mut c_void, memory: *const c_void) -> u32 {
    let (recorder, target, source) = attached::<2, SLOT>();
    // SAFETY: this slot was bound to a Destroy export.
    unsafe { recorder.destroy(target, source, ctx, memory) }
}

macro_rules! thunks {
    ($name:ident) => {
        [$name::<0>, $name::<1>, $name::<2>, $name::<3>, $name::<4>, $name::<5>, $name::<6>, $name::<7>]
    };
}
const CREATE: [Create; 8] = thunks!(create);
const DISPATCH: [Call; 8] = thunks!(dispatch);
const DESTROY: [Destroy; 8] = thunks!(destroy);

pub(super) fn route_for(name: &str, address: usize, source: Source, requested: impl FnOnce() -> bool) -> Option<usize> {
    if address == 0 {
        return None;
    }
    let op = match name {
        "ffxCreateContext" => 0,
        "ffxDispatch" => 1,
        "ffxDestroyContext" => 2,
        _ => return None,
    };
    if !requested() {
        return None;
    }
    preserve_last_error(|| {
        let recorder = RUNTIME.get_or_init(|| Recorder::new(CAPACITY).map(Arc::new)).as_ref()?;
        let Some(info) = mapping(address).filter(|i| i.Type == MEM_IMAGE && !i.AllocationBase.is_null()) else {
            recorder.missed_route(op != 1);
            return None;
        };
        let target = Target { address, provider: info.AllocationBase as usize };
        let start = if source == Source::Static { 0 } else { TARGETS_PER_SOURCE };
        for slot in start..start + TARGETS_PER_SOURCE {
            if *TARGETS[op][slot].get_or_init(|| target) == target {
                return Some(match op {
                    0 => CREATE[slot] as *const () as usize,
                    1 => DISPATCH[slot] as *const () as usize,
                    _ => DESTROY[slot] as *const () as usize,
                });
            }
        }
        // Leave this lookup bound to its own raw address when the bank is full.
        recorder.missed_route(op != 1);
        None
    })
}

pub(super) fn write_snapshot(out: &mut impl std::io::Write) -> std::io::Result<bool> {
    let Some(recorder) = RUNTIME.get().and_then(Option::as_ref) else { return Ok(false) };
    let Some((lost, records)) = recorder.snapshot() else {
        return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "FFX observation snapshot is unavailable"));
    };
    export::write(out, &recorder.session, lost, &records, recorder.manual_snapshot_info())?;
    Ok(true)
}

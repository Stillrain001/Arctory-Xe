use super::*;
use super::super::{Interpose, LOADER_DLL, Resource, wrap_with_observation};
use victory_loader::{ImportResolver, Provenance, Resolution};
use victory_pe::ImportSymbol;
use std::cell::{Cell, RefCell};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;
use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

#[derive(Clone, Copy)]
struct Plan {
    code: u32,
    last_error: u32,
    output: Option<usize>,
    read_header: bool,
}

const DEFAULT_PLAN: Plan = Plan {
    code: 0,
    last_error: 0x5678,
    output: None,
    read_header: false,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CallSeen {
    target: u8,
    context: usize,
    desc: usize,
    next: Option<usize>,
    memory: usize,
    last_error: u32,
    overlapped: bool,
}

type Gate = Arc<(Mutex<usize>, Condvar)>;

thread_local! {
    static PLAN: Cell<Plan> = const { Cell::new(DEFAULT_PLAN) };
    static CALLS: Cell<usize> = const { Cell::new(0) };
    static SEEN: Cell<Option<CallSeen>> = const { Cell::new(None) };
    static GATE: RefCell<Option<Gate>> = const { RefCell::new(None) };
}

fn arm(plan: Plan) {
    PLAN.set(plan);
    CALLS.set(0);
    SEEN.set(None);
    // SAFETY: LastError is thread-local and the mock expects this value.
    unsafe { SetLastError(0x1234) };
}

fn saw_one() -> CallSeen {
    assert_eq!(CALLS.get(), 1);
    // SAFETY: LastError is thread-local. No Win32 call here follows the original.
    assert_eq!(unsafe { GetLastError() }, PLAN.get().last_error);
    SEEN.get().unwrap()
}

fn mock(
    id: u8,
    context: *mut *mut c_void,
    desc: *mut Header,
    memory: *const c_void,
) -> u32 {
    // SAFETY: reading the current thread's LastError.
    let last_error = unsafe { GetLastError() };
    let plan = PLAN.get();
    CALLS.set(CALLS.get() + 1);
    let next = if plan.read_header && !desc.is_null() {
        // SAFETY: only set by a test which supplies a live Header.
        Some(unsafe { desc.read() }.next as usize)
    } else {
        None
    };
    let overlapped = GATE.with(|slot| {
        let gate = slot.borrow();
        let Some(gate) = gate.as_ref() else { return false };
        let (count, ready) = &**gate;
        let mut entered = count.lock().unwrap_or_else(|e| e.into_inner());
        *entered += 1;
        ready.notify_all();
        let (entered, _) = ready
            .wait_timeout_while(entered, Duration::from_secs(2), |n| *n < 2)
            .unwrap_or_else(|e| e.into_inner());
        *entered >= 2
    });
    SEEN.set(Some(CallSeen {
        target: id,
        context: context as usize,
        desc: desc as usize,
        next,
        memory: memory as usize,
        last_error,
        overlapped,
    }));
    if let Some(output) = plan.output {
        // SAFETY: tests requesting an output provide writable context storage.
        unsafe { context.write(output as *mut c_void) };
    }
    // SAFETY: deliberate mock effect on the current thread's LastError.
    unsafe { SetLastError(plan.last_error) };
    plan.code
}

unsafe extern "C" fn create_fn(context: *mut *mut c_void, desc: *mut Header, memory: *const c_void) -> u32 {
    mock(0, context, desc, memory)
}

unsafe extern "C" fn dispatch_fn(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    mock(1, context, desc, std::ptr::null())
}

unsafe extern "C" fn destroy_fn(context: *mut *mut c_void, memory: *const c_void) -> u32 {
    mock(2, context, std::ptr::null_mut(), memory)
}

unsafe extern "C" fn second_dispatch_fn(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    mock(3, context, desc, std::ptr::null())
}

fn create_target(provider: usize) -> Target {
    Target { address: create_fn as *const () as usize, provider }
}

fn dispatch_target(provider: usize) -> Target {
    Target { address: dispatch_fn as *const () as usize, provider }
}

fn destroy_target(provider: usize) -> Target {
    Target { address: destroy_fn as *const () as usize, provider }
}

fn context(value: usize) -> *mut c_void {
    value as *mut c_void
}

fn description() -> DispatchUpscale {
    DispatchUpscale {
        header: Header { kind: DISPATCH_UPSCALE, next: std::ptr::null_mut() },
        list: context(0x9080),
        resources: std::array::from_fn(|index| Resource {
            resource: context(if index % 2 == 0 { 0x100 + index } else { 0 }),
            description: std::array::from_fn(|word| (index * 10 + word) as u32),
            state: 0x40 + index as u32,
        }),
        jitter: [-0.0, f32::from_bits(0x7fa2_1234)],
        motion_scale: [1.0, -1.0],
        render_size: [1280, 720],
        upscale_size: [0, 0],
        enable_sharpening: 2,
        sharpness: 0.6,
        frame_time_delta: 16.0,
        pre_exposure: -0.0,
        reset: 7,
        camera_near: 0.05,
        camera_far: 900.0,
        camera_fov_angle_vertical: 1.0,
        view_space_to_meters_factor: 1.0,
        flags: 0x418,
    }
}

fn make_context(recorder: &Recorder, provider: usize, source: Source, value: usize) -> *mut c_void {
    let mut slot = context(0);
    arm(Plan { output: Some(value), ..DEFAULT_PLAN });
    // SAFETY: the mock writes only the provided context slot and accepts a null descriptor.
    let result = unsafe {
        recorder.create(create_target(provider), source, &mut slot, std::ptr::null_mut(), std::ptr::null())
    };
    assert_eq!(result, 0);
    assert_eq!(saw_one().last_error, 0x1234);
    assert_eq!(slot as usize, value);
    slot
}

fn dispatch(recorder: &Recorder, provider: usize, slot: &mut *mut c_void, source: Source) {
    arm(Plan { code: u32::MAX, ..DEFAULT_PLAN });
    // SAFETY: the mock accepts a null descriptor and borrows the live context slot.
    let result = unsafe { recorder.dispatch(dispatch_target(provider), source, slot, std::ptr::null_mut()) };
    assert_eq!(result, u32::MAX);
    assert_eq!(saw_one().last_error, 0x1234);
}

#[test]
fn preserves_exact_dispatch_chain_raw_fields_result_and_last_error() {
    let rec = Recorder::new(12).unwrap();
    let mut slot = make_context(&rec, 17, Source::Static, 0x3030);
    let mut payload = description();
    let mut first = Header { kind: 0x9011, next: &mut payload.header };
    let slot_ptr = &raw mut slot;
    let head = &raw mut first;
    let next = first.next as usize;
    arm(Plan { code: u32::MAX, read_header: true, ..DEFAULT_PLAN });
    // SAFETY: the mock and observer borrow the live chain and context.
    let result = unsafe { rec.dispatch(dispatch_target(17), Source::Dynamic, slot_ptr, head) };
    assert_eq!(result, u32::MAX);
    assert_eq!(
        saw_one(),
        CallSeen {
            target: 1, context: slot_ptr as usize, desc: head as usize,
            next: Some(next), memory: 0, last_error: 0x1234, overlapped: false,
        },
    );
    assert_eq!(first.next as usize, next);
    assert!(payload.header.next.is_null());
    assert_eq!(payload.jitter[1].to_bits(), 0x7fa2_1234);

    let (lost, records) = rec.snapshot().unwrap();
    assert_eq!(lost, 0);
    assert_eq!(records.len(), 2);
    let created = &records[0];
    let called = &records[1];
    assert!(matches!(&created.kind, EventKind::Create(_)));
    assert!(created.generation.is_some());
    assert_eq!(called.generation, created.generation);
    assert_eq!(called.handle, Some(0x3030));
    assert_eq!(called.provider, 17);
    assert_eq!(called.source, Source::Dynamic);
    // SAFETY: GetCurrentThreadId reads the current native thread identity.
    assert_eq!(called.thread_id, unsafe { GetCurrentThreadId() });
    assert_eq!(called.result, u32::MAX);
    assert!(called.seq > created.seq);
    #[cfg(feature = "diagnostics")]
    assert!(called.return_qpc.unwrap() >= called.entry_qpc.unwrap());
    let EventKind::Dispatch(Some(raw)) = &called.kind else {
        panic!("missing dispatch snapshot");
    };
    assert_eq!(raw.guest_list, payload.list as usize);
    assert_eq!(raw.jitter_bits, [0x8000_0000, 0x7fa2_1234]);
    for (index, observed) in raw.slots.iter().enumerate() {
        let theirs = &payload.resources[index];
        assert_eq!(observed.guest_address, theirs.resource as usize);
        assert_eq!(observed.description, theirs.description);
        assert_eq!(observed.state, theirs.state);
    }
}

#[test]
fn creation_and_destruction_preserve_arguments_results_and_generation() {
    let rec = Recorder::new(20).unwrap();
    let mut slot = context(0);
    let slot_ptr = &raw mut slot;
    let mut payload = CreateUpscale {
        header: Header { kind: CREATE_UPSCALE, next: std::ptr::null_mut() },
        flags: 0x11,
        max_render: [1280, 720],
        max_output: [1920, 1080],
        message: 0,
    };
    let head = &raw mut payload.header;
    let memory = &7u32 as *const u32 as *const c_void;
    arm(Plan { output: Some(0x4141), read_header: true, ..DEFAULT_PLAN });
    // SAFETY: all parameters refer to live storage; the mock only writes the slot.
    let result = unsafe { rec.create(create_target(4), Source::Static, slot_ptr, head, memory) };
    assert_eq!(result, 0);
    assert_eq!(
        saw_one(),
        CallSeen {
            target: 0, context: slot_ptr as usize, desc: head as usize,
            next: Some(0), memory: memory as usize, last_error: 0x1234, overlapped: false,
        },
    );

    for code in [u32::MAX, 0] {
        arm(Plan { code, output: (code == 0).then_some(0), ..DEFAULT_PLAN });
        // SAFETY: borrowed live slot and original memory identity.
        let result = unsafe { rec.destroy(destroy_target(4), Source::Dynamic, slot_ptr, memory) };
        assert_eq!(result, code);
        assert_eq!(
            saw_one(),
            CallSeen {
                target: 2, context: slot_ptr as usize, desc: 0,
                next: None, memory: memory as usize, last_error: 0x1234, overlapped: false,
            },
        );
        let mut borrowed_handle = context(0x4141);
        dispatch(&rec, 4, &mut borrowed_handle, Source::Static);
    }
    assert!(slot.is_null());
    let mut recreated = make_context(&rec, 4, Source::Dynamic, 0x4141);
    dispatch(&rec, 4, &mut recreated, Source::Static);

    let (lost, records) = rec.snapshot().unwrap();
    assert_eq!(lost, 0);
    let initially = records[0].generation.unwrap();
    assert!(matches!(&records[0].kind, EventKind::Create(Some(_))));
    assert!(matches!(&records[1].kind, EventKind::Destroy));
    assert_eq!(records[1].result, u32::MAX);
    assert_eq!(records[1].generation, Some(initially));
    assert_eq!(records[2].generation, None);
    assert_eq!(records[3].generation, None);
    assert_eq!(records[4].generation, None);
    let reused = records[5].generation.unwrap();
    assert_ne!(reused, initially);
    assert_eq!(records[6].generation, Some(reused));
}

#[test]
fn failed_create_and_unreadable_descriptor_still_return_original_error() {
    let rec = Recorder::new(12).unwrap();
    let mut slot = context(0);
    let unreadable = context(1).cast::<Header>();
    arm(Plan { code: 6, output: Some(0xe00), ..DEFAULT_PLAN });
    // SAFETY: the mock will not dereference desc. The observer can skip unreadable metadata.
    let create = unsafe {
        rec.create(create_target(3), Source::Dynamic, &mut slot, unreadable, std::ptr::null())
    };
    assert_eq!(create, 6);
    assert_eq!(saw_one().desc, unreadable as usize);
    assert_eq!(slot as usize, 0xe00);

    arm(Plan { code: 0xc012_ffff, ..DEFAULT_PLAN });
    // SAFETY: same as above, with a live slot and the mock-only descriptor pointer.
    let dispatch = unsafe { rec.dispatch(dispatch_target(3), Source::Static, &mut slot, unreadable) };
    assert_eq!(dispatch, 0xc012_ffff);
    let seen = saw_one();
    assert_eq!(seen.desc, unreadable as usize);
    assert_eq!(seen.last_error, 0x1234);

    let (_, records) = rec.snapshot().unwrap();
    for event in &records {
        assert_eq!(event.generation, None);
    }
    // Metadata capture may discard unreadable calls; any stored payload has to admit uncertainty.
    assert!(records.iter().all(|event| !matches!(
        &event.kind, EventKind::Dispatch(Some(_)) | EventKind::Create(Some(_))
    )));
}

struct Fixed(usize);

impl ImportResolver for Fixed {
    fn resolve(&self, _: &str, _: &ImportSymbol) -> Resolution {
        Resolution::Found { address: self.0, provenance: Provenance::Title }
    }
}

fn resolve(source: Source, name: &str, address: usize, enabled: bool) -> usize {
    match source {
        Source::Static => {
            let interpose = Interpose { inner: &Fixed(address) };
            let symbol = ImportSymbol::Name { hint: 0, name: name.into() };
            let Resolution::Found { address: found, provenance } = interpose
                .resolve_with_observation(LOADER_DLL, &symbol, || enabled)
            else {
                panic!("mock title export was lost");
            };
            assert_eq!(provenance, if found == address { Provenance::Title } else { Provenance::Hle });
            found
        }
        Source::Dynamic => wrap_with_observation(LOADER_DLL, name, address, || enabled),
    }
}

#[test]
fn static_and_dynamic_entries_forward_the_same_abi_and_keep_saved_targets() {
    let make = create_fn as *const () as usize;
    let run = dispatch_fn as *const () as usize;
    let other_run = second_dispatch_fn as *const () as usize;
    let free = destroy_fn as *const () as usize;
    for source in [Source::Static, Source::Dynamic] {
        for (name, address) in [("ffxCreateContext", make), ("ffxDispatch", run), ("ffxDestroyContext", free)] {
            assert_eq!(resolve(source, name, address, false), address);
        }
        assert_eq!(resolve(source, "ffxQuery", run, true), run);
        assert_eq!(resolve(source, "ffxDispatch", 0, true), 0);
    }
    let mut slot = context(0);
    let mut desc = description();
    let mut head = Header { kind: 0x9011, next: &mut desc.header };
    let slot_ptr = &raw mut slot;
    let head_ptr = &raw mut head;
    let memory = (&desc as *const DispatchUpscale).cast::<c_void>();
    assert!(RUNTIME.get().is_none());
    let cycle = |first, second, opaque| {
        let create = resolve(first, "ffxCreateContext", make, true);
        let saved = resolve(second, "ffxDispatch", run, true);
        let later = resolve(second, "ffxDispatch", other_run, true);
        let destroy = resolve(first, "ffxDestroyContext", free, true);
        assert_ne!(create, make);
        assert_ne!(saved, run);
        assert_ne!(later, other_run);
        assert_ne!(destroy, free);

        // SAFETY: each observed export uses the corresponding FFX C ABI.
        let (create, saved, later, destroy) = unsafe {
            (
                std::mem::transmute::<usize, Create>(create),
                std::mem::transmute::<usize, Call>(saved),
                std::mem::transmute::<usize, Call>(later),
                std::mem::transmute::<usize, Destroy>(destroy),
            )
        };
        arm(Plan { output: Some(opaque), read_header: true, ..DEFAULT_PLAN });
        // SAFETY: the test holds live context storage and descriptor chain throughout.
        assert_eq!(unsafe { create(slot_ptr, head_ptr, memory) }, 0);
        assert_eq!(saw_one(), CallSeen {
            target: 0, context: slot_ptr as usize, desc: head_ptr as usize,
            next: Some(head.next as usize), memory: memory as usize, last_error: 0x1234, overlapped: false,
        });
        assert_eq!(slot as usize, opaque);

        for (call, target) in [(saved, 1), (later, 3), (saved, 1)] {
            arm(Plan { code: u32::MAX, read_header: true, ..DEFAULT_PLAN });
            // SAFETY: same live context and descriptor chain.
            assert_eq!(unsafe { call(slot_ptr, head_ptr) }, u32::MAX);
            assert_eq!(saw_one(), CallSeen {
                target, context: slot_ptr as usize, desc: head_ptr as usize,
                next: Some(head.next as usize), memory: 0, last_error: 0x1234, overlapped: false,
            });
        }
        arm(Plan { output: Some(0), ..DEFAULT_PLAN });
        // SAFETY: the mock destroy mutates only this live context storage.
        assert_eq!(unsafe { destroy(slot_ptr, memory) }, 0);
        assert_eq!(saw_one(), CallSeen {
            target: 2, context: slot_ptr as usize, desc: 0,
            next: None, memory: memory as usize, last_error: 0x1234, overlapped: false,
        });
    };
    cycle(Source::Static, Source::Dynamic, 0x40c0);
    cycle(Source::Dynamic, Source::Static, 0x40c0);
    assert!(slot.is_null());

    let (lost, records) = RUNTIME.get().unwrap().as_ref().unwrap().snapshot().unwrap();
    assert_eq!(lost, 0);
    assert_eq!(records.len(), 10);
    let (first, second) = records.split_at(5);
    for (created_in, dispatched_in, calls) in [
        (Source::Static, Source::Dynamic, first),
        (Source::Dynamic, Source::Static, second),
    ] {
        assert!(matches!(calls[0].kind, EventKind::Create(_)));
        assert!(matches!(calls[4].kind, EventKind::Destroy));
        let generation = calls[0].generation.unwrap();
        assert!(calls.iter().all(|e| e.handle == Some(0x40c0) && e.generation == Some(generation)));
        assert_eq!(calls[0].source, created_in);
        assert_eq!(calls[4].source, created_in);
        assert!(calls[1..4].iter().all(|e| e.source == dispatched_in && e.result == u32::MAX));
    }
    assert_ne!(first[0].generation, second[0].generation);

    let mut json = Vec::new();
    assert!(super::super::write_passive_observations(&mut json).unwrap());
    let json = String::from_utf8(json).unwrap();
    assert!(json.starts_with(r#"{"version":1,"session":"ffx-"#));
    assert!(json.contains(r#""coverage":{"complete":false,"dropped":0}"#));
    assert_eq!(json.matches(r#""kind":"dispatch""#).count(), 6);
    #[cfg(feature = "diagnostics")]
    assert!(json.contains(r#""process":{"session_id":"#) && json.contains(r#""clock_source":"QPC""#));
    assert_eq!(json.matches(r#""executed":false"#).count(), 6);
    assert_eq!(json.matches(r#""ffx_description":"#).count(), 42);
    assert!(json.contains(r#""index":1,"present":false,"guest":null,"guest_address":null,"ffx_description":[10, 11, 12, 13, 14, 15, 16, 17],"ffx_state":65"#));
    assert!(json.contains(r#""jitter_bits":[2147483648, 2141327924]"#));
    assert!(json.contains(r#""context_generation":"#));
    assert!(json.contains(r#""allocation_epoch":null,"producer":null,"queue":null,"subresource":null"#));

    // An uncovered lifecycle export stays raw and makes subsequent associations uncertain.
    assert_eq!(resolve(Source::Dynamic, "ffxDestroyContext", 1, true), 1);
    cycle(Source::Static, Source::Dynamic, 0x40c0);
    let (lost, records) = RUNTIME.get().unwrap().as_ref().unwrap().snapshot().unwrap();
    assert_eq!(lost, 1);
    assert_eq!(records.len(), 15);
    assert!(records[10..].iter().all(|e| e.generation.is_none()));
}

#[test]
fn a_late_destroy_cannot_retire_a_recreated_handle() {
    let rec = Recorder::new(8).unwrap();
    let mut old = make_context(&rec, 10, Source::Static, 0x2000);
    let target = destroy_target(10);
    let mut delayed = rec.event(target, Source::Dynamic, &mut old, EventKind::Destroy);
    rec.capture_handle(&mut delayed, &mut old, true);
    let old_generation = delayed.generation.unwrap();

    let mut new = make_context(&rec, 10, Source::Dynamic, 0x2000);
    rec.finish_destroy(delayed);
    dispatch(&rec, 10, &mut new, Source::Static);

    let (lost, records) = rec.snapshot().unwrap();
    assert_eq!(lost, 0);
    assert_eq!(records[2].generation, Some(old_generation));
    assert_ne!(records[1].generation, Some(old_generation));
    assert_eq!(records[3].generation, records[1].generation);
}

#[test]
fn a_dropped_create_does_not_reuse_a_stale_generation() {
    let rec = Recorder::new(8).unwrap();
    let mut old = make_context(&rec, 10, Source::Static, 0x2000);
    let guard = rec.state.lock().unwrap();
    let mut new = make_context(&rec, 10, Source::Dynamic, 0x2000);
    drop(guard);
    dispatch(&rec, 10, &mut new, Source::Static);
    dispatch(&rec, 10, &mut old, Source::Dynamic);
    let (lost, records) = rec.snapshot().unwrap();
    assert_eq!(lost, 1);
    assert!(records[0].generation.is_some());
    assert_eq!(records[1].generation, None);
    assert_eq!(records[2].generation, None);
}

#[test]
fn full_or_contended_observation_never_blocks_original() {
    let rec = Recorder::new(1).unwrap();
    let mut slot = make_context(&rec, 71, Source::Static, 0x6161);
    dispatch(&rec, 71, &mut slot, Source::Dynamic);
    dispatch(&rec, 71, &mut slot, Source::Dynamic);
    let (lost, kept) = rec.snapshot().unwrap();
    assert!(lost >= 2);
    assert!(kept.len() <= 1);

    let guard = rec.state.lock().unwrap();
    let (done, heard) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut slot = context(0x6161);
            dispatch(&rec, 71, &mut slot, Source::Static);
            done.send(()).unwrap();
        });
        let while_locked = heard.recv_timeout(Duration::from_secs(4));
        drop(guard);
        assert!(while_locked.is_ok(), "original blocked on observer's lock");
    });
    assert!(rec.snapshot().unwrap().0 > lost);
}

#[test]
fn concurrent_dispatches_scope_reused_opaque_handles_by_provider() {
    let rec = Recorder::new(64).unwrap();
    let mut a = make_context(&rec, 3, Source::Static, 0x9999);
    let mut b = make_context(&rec, 7, Source::Dynamic, 0x9999);
    let (_, recorded) = rec.snapshot().unwrap();
    let generation_a = recorded[0].generation.unwrap();
    let generation_b = recorded[1].generation.unwrap();
    assert_ne!(generation_a, generation_b);

    let gate = Arc::new((Mutex::new(0), Condvar::new()));
    std::thread::scope(|scope| {
        for (provider, source) in [(3, Source::Dynamic), (7, Source::Static)] {
            let gate = Arc::clone(&gate);
            let rec = &rec;
            scope.spawn(move || {
                GATE.with(|local| *local.borrow_mut() = Some(gate));
                let mut slot = context(0x9999);
                dispatch(rec, provider, &mut slot, source);
                assert!(saw_one().overlapped, "observer serialized the original calls");
                GATE.with(|local| *local.borrow_mut() = None);
            });
        }
    });
    dispatch(&rec, 3, &mut a, Source::Dynamic);
    dispatch(&rec, 7, &mut b, Source::Static);
    let (_, records) = rec.snapshot().unwrap();
    assert!(records.len() >= 4);
    for event in &records[2..] {
        if let Some(actual) = event.generation {
            let expected = if event.provider == 3 { generation_a } else { generation_b };
            assert_eq!(actual, expected);
        }
    }
    assert_eq!(records[records.len() - 2].generation, Some(generation_a));
    assert_eq!(records[records.len() - 1].generation, Some(generation_b));
}

fn decoded_dispatch(recorder: &Recorder, provider: usize, slot: &mut *mut c_void) {
    let mut desc = description();
    arm(Plan { code: u32::MAX, ..DEFAULT_PLAN });
    // SAFETY: the original mock borrows the context and descriptor.
    let result = unsafe { recorder.dispatch(dispatch_target(provider), Source::Dynamic, slot, &mut desc.header) };
    assert_eq!(result, u32::MAX);
    assert_eq!(saw_one().last_error, 0x1234);
}

#[test]
fn capture_windows_preserve_early_and_target_dispatches_with_separate_capacity() {
    let rec = Recorder::with_windows(1, auto::windows("64", Some("80:64")).unwrap()).unwrap();
    let mut first = make_context(&rec, 20, Source::Static, 0x1000);
    let _extra = make_context(&rec, 20, Source::Static, 0x2000);
    for _ in 0..144 {
        decoded_dispatch(&rec, 20, &mut first);
    }
    let directory = tempfile::tempdir().unwrap();
    auto::save(&rec, directory.path(), 1, None).unwrap();

    for (name, begin, end) in [("startup", 1, 64), ("target", 80, 143)] {
        let json = std::fs::read_to_string(directory.path().join(format!("{name}.json"))).unwrap();
        assert!(json.contains(&format!(r#""window":"{name}","status":"finished","first_dispatch":{begin},"last_dispatch":{end}"#)));
        assert!(json.contains(r#""entered":64,"returned":64,"retained":64,"decoded":64,"missing_returned":0"#));
        assert!(json.contains(r#""coverage":{"complete":false,"dropped":1}"#));
        assert!(json.contains(r#""seen_dispatch_ordinal":144"#));
        assert_eq!(json.matches(r#""kind":"dispatch""#).count(), 64);
        assert_eq!(json.matches(r#""writer_event":null,"first_consumer":null"#).count(), 64);
        assert!(json.contains(&format!(r#""dispatch_ordinal":{begin},"context_slot""#)));
        assert!(json.contains(&format!(r#""dispatch_ordinal":{end},"context_slot""#)));
        assert!(!json.contains(&format!(r#""dispatch_ordinal":{},"context_slot""#, end + 1)));
    }

    for (startup, target) in [
        ("65", None), ("0", None), ("1", Some("1:64")), ("1", Some("9:65")),
        ("1", Some("5")), ("1", Some("18446744073709551615:2")),
    ] {
        assert!(auto::windows(startup, target).is_err());
    }
}

fn wait_for_snapshot(path: &std::path::Path, expected: &str) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    loop {
        if let Ok(json) = std::fs::read_to_string(path)
            && json.contains(expected)
        {
            return json;
        }
        assert!(std::time::Instant::now() < deadline, "missing {expected} in {path:?}");
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[test]
fn worker_saves_initial_periodic_and_final_snapshots() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("session");
    let rec = Arc::new(Recorder::with_windows(8, auto::windows("2", Some("7:1")).unwrap()).unwrap());
    let capture = auto::start(Arc::clone(&rec), root.clone(), Duration::from_millis(20)).unwrap();
    let path = root.join("startup.json");
    let initial = wait_for_snapshot(&path, r#""status":"waiting""#);
    assert!(initial.contains(r#""snapshot_sequence":1"#));
    let mut slot = make_context(&rec, 4, Source::Static, 0x1234);
    decoded_dispatch(&rec, 4, &mut slot);
    let periodic = wait_for_snapshot(&path, r#""retained":1,"decoded":1"#);
    assert!(periodic.contains(r#""status":"open""#));
    assert!(periodic.contains(r#""ended_unix_ms":null"#));

    drop(capture);
    let final_json = std::fs::read_to_string(path).unwrap();
    assert!(final_json.contains(r#""status":"closed_early""#));
    assert!(!final_json.contains(r#""capture_closed_unix_ms":null"#));
    let target = std::fs::read_to_string(root.join("target.json")).unwrap();
    assert!(target.contains(r#""status":"closed_early""#));
    assert!(target.contains(r#""started_unix_ms":null"#));
}

#[test]
fn missing_records_and_unstable_identity_remain_explicit() {
    let rec = Recorder::with_windows(8, auto::windows("3", None).unwrap()).unwrap();
    let mut slot = make_context(&rec, 4, Source::Static, 0x1234);
    decoded_dispatch(&rec, 4, &mut slot);
    // The observer cannot attach or publish the second call while its ledger is busy.
    let mut state = rec.state.lock().unwrap();
    decoded_dispatch(&rec, 4, &mut slot);
    let EventKind::Dispatch(Some(raw)) = &mut state.events[1].kind else {
        panic!("missing first dispatch");
    };
    raw.slots[0].resolution = victory_gpu::ffx_observation::Resolution {
        first_serial: Some(73), ambiguous: true,
    };
    drop(state);
    dispatch(&rec, 4, &mut slot, Source::Static);
    let directory = tempfile::tempdir().unwrap();
    auto::save(&rec, directory.path(), 1, None).unwrap();
    let json = std::fs::read_to_string(directory.path().join("startup.json")).unwrap();
    assert!(json.contains(r#""coverage":{"complete":false,"dropped":2}"#));
    assert!(json.contains(r#""returned":3,"retained":2,"decoded":1,"missing_returned":1"#));
    assert!(json.contains(r#""snapshot_status":"unknown""#));
    assert!(json.contains(r#""host":null,"host_status":"pending","allocation_epoch":null,"producer":null,"queue":null,"subresource":null,"resolution":{"status":"ambiguous","source":"same_thread_hosted_with","first_host_serial":73}"#));
    assert!(json.contains(r#""writer_event":null,"first_consumer":null"#));
}

#[test]
fn concurrent_window_calls_keep_contexts_and_ordinals_distinct() {
    let rec = Recorder::with_windows(8, auto::windows("4", None).unwrap()).unwrap();
    let _first = make_context(&rec, 7, Source::Static, 0x12);
    let _second = make_context(&rec, 7, Source::Static, 0x34);
    let gate = Arc::new((Mutex::new(0), Condvar::new()));
    std::thread::scope(|scope| {
        for handle in [0x12, 0x34] {
            let gate = Arc::clone(&gate);
            let rec = &rec;
            scope.spawn(move || {
                GATE.with(|local| *local.borrow_mut() = Some(gate));
                decoded_dispatch(rec, 7, &mut context(handle));
                assert!(saw_one().overlapped);
            });
        }
    });
    for handle in [0x12, 0x34] {
        decoded_dispatch(&rec, 7, &mut context(handle));
    }
    let (_, records) = rec.snapshot().unwrap();
    let first = records[0].generation.unwrap();
    let second = records[1].generation.unwrap();
    assert_ne!(first, second);
    let mut ordinals: Vec<_> = records.iter().filter_map(|event| event.dispatch_ordinal).collect();
    ordinals.sort_unstable();
    ordinals.dedup();
    assert_eq!(ordinals.len(), records.len() - 2);
    assert!(ordinals.ends_with(&[3, 4]));
    for event in &records[2..] {
        if let Some(generation) = event.generation {
            assert_eq!(generation, if event.handle == Some(0x12) { first } else { second });
        }
    }
    let progress = rec.windows[0].progress(None);
    assert_eq!((progress.entered, progress.returned, progress.status), (4, 4, "finished"));
}

#[test]
fn failed_export_retains_previous_snapshot_and_isolated_original() {
    use std::io::{self, Write};

    let directory = tempfile::tempdir().unwrap();
    auto::publish(directory.path(), "startup", |out| out.write_all(b"saved")).unwrap();
    let error = auto::publish(directory.path(), "startup", |out| {
        out.write_all(b"incomplete")?;
        Err(io::Error::other("mock disk error"))
    });
    assert!(error.is_err());
    assert_eq!(std::fs::read(directory.path().join("startup.json")).unwrap(), b"saved");
    assert!(!directory.path().join(".startup.tmp").exists());

    let rec = Arc::new(Recorder::with_windows(8, auto::windows("1", None).unwrap()).unwrap());
    // The worker can't create a session directory at an existing file.
    let capture = auto::start(Arc::clone(&rec), directory.path().join("startup.json"), Duration::from_millis(20)).unwrap();
    let mut slot = make_context(&rec, 5, Source::Static, 0x45);
    decoded_dispatch(&rec, 5, &mut slot);
    drop(capture);
    assert_eq!(rec.seen_dispatches(), 1);
    assert_eq!(std::fs::read(directory.path().join("startup.json")).unwrap(), b"saved");
}

#[test]
fn graceful_cpu_process_exit_persists_final_snapshot() {
    const CHILD_ROOT: &str = "VICTORY_TEST_FFX_CHILD_ROOT";
    if let Some(path) = std::env::var_os(CHILD_ROOT) {
        let rec = Arc::new(Recorder::with_windows(8, auto::windows("2", None).unwrap()).unwrap());
        let _capture = auto::start(Arc::clone(&rec), path.into(), Duration::from_secs(60)).unwrap();
        let mut slot = make_context(&rec, 3, Source::Static, 0x7777);
        decoded_dispatch(&rec, 3, &mut slot);
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("child");
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "modules::fidelityfx::passive::tests::graceful_cpu_process_exit_persists_final_snapshot"])
        .env(CHILD_ROOT, &root)
        .output().unwrap();
    assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stdout));
    let json = std::fs::read_to_string(root.join("startup.json")).unwrap();
    assert!(json.contains(r#""status":"closed_early""#));
    assert!(json.contains(r#""retained":1,"decoded":1"#));
}

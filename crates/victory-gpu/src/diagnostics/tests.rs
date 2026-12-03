use super::*;
use std::any::TypeId;
use std::collections::HashSet;
use std::sync::Barrier;
use std::thread;

#[test]
fn object_kinds_have_distinct_types_and_wire_tags() {
    let types = [
        TypeId::of::<ResourceId>(),
        TypeId::of::<CommandListId>(),
        TypeId::of::<QueueId>(),
        TypeId::of::<DescriptorHeapId>(),
        TypeId::of::<FenceId>(),
        TypeId::of::<ThreadInstanceId>(),
    ];
    assert_eq!(types.into_iter().collect::<HashSet<_>>().len(), types.len());

    let same = 17;
    let objects = [
        EventObject::Resource(ResourceAllocation {
            id: ResourceId::from_raw(same).unwrap(),
            generation: AllocationGeneration::from_raw(1).unwrap(),
        }),
        EventObject::CommandList(CommandListRecording {
            id: CommandListId::from_raw(same).unwrap(),
            generation: RecordingGeneration::from_raw(1).unwrap(),
        }),
        EventObject::Queue(QueueId::from_raw(same).unwrap()),
        EventObject::DescriptorHeap(DescriptorHeapId::from_raw(same).unwrap()),
        EventObject::Fence(FenceId::from_raw(same).unwrap()),
        EventObject::Thread(ThreadInstanceId::from_raw(same).unwrap()),
    ];
    let thread = ThreadInstanceId::allocate().unwrap();
    for (index, object) in objects.into_iter().enumerate() {
        let event = DiagnosticEvent::new(EventKind::OBJECT_CREATED, Timestamp::now(), thread, Some(object), None).unwrap();
        let wire = event.to_bytes();
        assert_eq!(wire[6], (index + 1) as u8);
        assert_eq!(DiagnosticEvent::from_bytes(&wire), Ok(event));
    }
}

#[test]
fn object_and_event_ids_are_unique_under_concurrent_allocation() {
    let start = Barrier::new(8);
    let (objects, events) = thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    let thread = ThreadInstanceId::allocate().unwrap();
                    let mut objects = vec![thread.get()];
                    let mut events = Vec::new();
                    for _ in 0..64 {
                        let resource = ResourceIdentity::allocate().unwrap().allocation();
                        let recording = CommandListIdentity::allocate().unwrap().recording();
                        objects.extend([
                            resource.id.get(),
                            recording.id.get(),
                            QueueId::allocate().unwrap().get(),
                            DescriptorHeapId::allocate().unwrap().get(),
                            FenceId::allocate().unwrap().get(),
                        ]);
                        let event = DiagnosticEvent::new(EventKind::OBJECT_CREATED, Timestamp::now(), thread, None, None).unwrap();
                        events.push(event.id());
                    }
                    (objects, events)
                })
            })
            .collect();
        let mut objects = Vec::new();
        let mut events = Vec::new();
        for worker in workers {
            let (ids, event_ids) = worker.join().unwrap();
            objects.extend(ids);
            events.extend(event_ids);
        }
        (objects, events)
    });
    assert_eq!(objects.iter().collect::<HashSet<_>>().len(), objects.len());
    assert_eq!(events.iter().collect::<HashSet<_>>().len(), events.len());
}

#[test]
fn reset_advances_recording_generation_without_changing_list_id() {
    let mut list = CommandListIdentity::allocate().unwrap();
    let first = list.recording();
    let second = list.advance_recording().unwrap();
    let third = list.advance_recording().unwrap();
    assert_eq!(first.id, second.id);
    assert_eq!(first.id, third.id);
    assert_eq!(first.generation.get(), 1);
    assert_eq!(second.generation.get(), 2);
    assert_eq!(third.generation.get(), 3);
    assert_eq!(list.recording(), third);
}

#[test]
fn a_new_object_at_the_same_va_has_a_new_id_and_allocation_generation() {
    let va = 0x10000;
    let (old, retired) = {
        let owner = ResourceIdentity::allocate().unwrap();
        let old = (va, owner.allocation());
        let thread = ThreadInstanceId::allocate().unwrap();
        let retired = DiagnosticEvent::new(
            EventKind::OBJECT_RELEASED,
            Timestamp::now(),
            thread,
            Some(EventObject::Resource(old.1)),
            None,
        )
        .unwrap();
        (old, retired)
    };
    let replacement = (va, ResourceIdentity::allocate().unwrap().allocation());
    assert_eq!(old.0, replacement.0);
    assert_ne!(old.1.id, replacement.1.id);
    assert!(old.1.generation < replacement.1.generation);
    assert_eq!(DiagnosticEvent::from_bytes(&retired.to_bytes()).unwrap().object, Some(EventObject::Resource(old.1)));
}

#[test]
fn replacement_backing_keeps_the_resource_id_but_not_the_generation() {
    let mut resource = ResourceIdentity::allocate().unwrap();
    let old = resource.allocation();
    let replacement = resource.replace_allocation().unwrap();
    assert_eq!(old.id, replacement.id);
    assert!(old.generation < replacement.generation);
    assert_eq!(resource.allocation(), replacement);
}

#[test]
fn timestamp_is_monotonic_within_and_across_threads() {
    let first = Timestamp::now();
    #[cfg(windows)]
    assert_eq!((first.source(), first.unit()), (ClockSource::Qpc, TimeUnit::CounterTicks));
    #[cfg(not(windows))]
    assert_eq!((first.source(), first.unit()), (ClockSource::ProcessInstant, TimeUnit::Nanoseconds));
    let last = thread::spawn(move || {
        let mut previous = first.ticks();
        for _ in 0..1024 {
            let next = Timestamp::now().ticks();
            assert!(next >= previous);
            previous = next;
        }
        previous
    })
    .join()
    .unwrap();
    assert!(Timestamp::now().ticks() >= last);
}

#[test]
fn v1_envelope_preserves_optional_relations_and_unfamiliar_kinds() {
    let kind = EventKind::from_code(0xf123).unwrap();
    let timestamp = Timestamp::from_parts(0x0123_4567_89ab_cdef, ClockSource::ProcessInstant, TimeUnit::Nanoseconds);
    let thread = ThreadInstanceId::allocate().unwrap();
    let parent = DiagnosticEvent::new(EventKind::OBJECT_CREATED, timestamp, thread, None, None).unwrap();
    let child = DiagnosticEvent::new(kind, timestamp, thread, None, Some(parent.id())).unwrap();

    let wire = child.to_bytes();
    assert_eq!(child.version(), 1);
    assert_eq!(wire.len(), 56);
    assert_eq!(&wire[..8], &[1, 0, 0x23, 0xf1, 1, 1, 0, 0]);
    assert_eq!(&wire[16..24], &[0xef, 0xcd, 0xab, 0x89, 0x67, 0x45, 0x23, 0x01]);
    assert_eq!(&wire[32..48], &[0; 16]);
    assert_eq!(&wire[48..56], &parent.id().get().to_le_bytes());
    assert_eq!(DiagnosticEvent::from_bytes(&wire), Ok(child));
    assert_eq!(DiagnosticEvent::from_bytes(&parent.to_bytes()), Ok(parent));
}

#[test]
fn decoder_rejects_bad_versions_lengths_and_subjects() {
    let list = CommandListIdentity::allocate().unwrap();
    let valid = DiagnosticEvent::new(
        EventKind::COMMAND_LIST_RESET,
        Timestamp::now(),
        ThreadInstanceId::allocate().unwrap(),
        Some(EventObject::CommandList(list.recording())),
        None,
    )
    .unwrap()
    .to_bytes();

    assert_eq!(DiagnosticEvent::from_bytes(&[]), Err(EventDecodeError::WrongSize));
    assert_eq!(DiagnosticEvent::from_bytes(&[2, 0]), Err(EventDecodeError::UnsupportedVersion(2)));
    assert_eq!(DiagnosticEvent::from_bytes(&valid[..55]), Err(EventDecodeError::WrongSize));

    let mut invalid = valid;
    invalid[40..48].fill(0);
    assert_eq!(DiagnosticEvent::from_bytes(&invalid), Err(EventDecodeError::InvalidObject));
    invalid = valid;
    invalid[24..32].fill(0);
    assert_eq!(DiagnosticEvent::from_bytes(&invalid), Err(EventDecodeError::InvalidThreadId));
    invalid = valid;
    invalid[7] = 1;
    assert_eq!(DiagnosticEvent::from_bytes(&invalid), Err(EventDecodeError::NonzeroReservedByte));
}

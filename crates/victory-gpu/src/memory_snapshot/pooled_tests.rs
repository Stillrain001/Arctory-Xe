use super::*;

const PARENT: BackingId = BackingId(10);
const OLD: LeaseId = LeaseId(11);
const NEXT: LeaseId = LeaseId(12);

fn step<const N: usize>(recorder: &Recorder<N>, events: &[PoolEvent]) {
    assert!(recorder.record(1, 7, &events.iter().copied().map(Event::Pool).collect::<Vec<_>>()));
}

fn heap() -> PoolEvent {
    PoolEvent::HeapCreated { id: PARENT, kind: HeapKind::Shared, bytes: 256 }
}

fn cut(id: LeaseId, offset: u64) -> PoolEvent {
    PoolEvent::LeaseAcquired { id, parent: PARENT, offset, bytes: 64 }
}

fn bind<const N: usize>(recorder: &Recorder<N>, resource: ResourceId, owner: Owner, lease: LeaseId) {
    assert!(recorder.record(1, 8, &[
        Event::LogicalCreated { id: resource, owner, wrapper_serial: 0, logical_bytes: Some(11) },
        Event::Pool(PoolEvent::Bound { lease, resource, side: Side::Primary }),
        Event::HoldAdded { resource, holder: Holder::Owner },
    ]));
}

fn unbind<const N: usize>(recorder: &Recorder<N>, resource: ResourceId, lease: LeaseId) {
    assert!(recorder.record(1, 9, &[
        Event::HoldRemoved { resource, holder: Holder::Owner },
        Event::Pool(PoolEvent::Unbound { lease, resource, side: Side::Primary }),
        Event::LogicalEnded { resource },
    ]));
}

#[test]
fn two_logical_wrappers_share_one_extent_one_parent() {
    let recorder = Recorder::<50>::new();
    step(&recorder, &[heap(), cut(OLD, 0)]);
    bind(&recorder, ResourceId(2), Owner::RegisteredMirror, OLD);
    bind(&recorder, ResourceId(3), Owner::LooseMirror, OLD);
    let ledger = Ledger::replay(&recorder.snapshot());
    assert_eq!(ledger.backings.len(), 1);
    assert_eq!(ledger.leases[&OLD].resources.len(), 2);
    assert_eq!(ledger.totals(Owner::SharedHeap).shared_heaps, Totals { active: 64, pool_idle: 192, ..Totals::default() });
    unbind(&recorder, ResourceId(2), OLD);
    let ledger = Ledger::replay(&recorder.snapshot());
    assert!(!ledger.tainted());
    assert_eq!(ledger.totals(Owner::SharedHeap).shared_heaps.active, 64);
}

#[test]
fn same_offset_needs_a_new_lease_and_heap_detach_is_not_release() {
    let recorder = Recorder::<40>::new();
    step(&recorder, &[heap(), cut(OLD, 64), PoolEvent::Resting(OLD)]);
    let resting = Ledger::replay(&recorder.snapshot());
    assert_eq!(resting.totals(Owner::SharedHeap).shared_heaps.retired, 64);
    step(&recorder, &[PoolEvent::Returned(OLD), cut(NEXT, 64)]);
    let reused = Ledger::replay(&recorder.snapshot());
    assert_eq!(reused.leases[&OLD].phase, LeasePhase::Returned);
    assert_eq!(reused.leases[&NEXT].phase, LeasePhase::CheckedOut);
    assert_eq!(reused.totals(Owner::SharedHeap).shared_heaps.active, 64);
    step(&recorder, &[PoolEvent::Resting(NEXT), PoolEvent::Returned(NEXT), PoolEvent::HeapDetached(PARENT)]);
    step(&recorder, &[PoolEvent::HeapCreated { id: BackingId(20), kind: HeapKind::Shared, bytes: 256 }]);
    let ledger = Ledger::replay(&recorder.snapshot());
    assert!(!ledger.tainted());
    assert_eq!(ledger.backings[&PARENT].released_ticks, None);
    assert_eq!(ledger.totals(Owner::SharedHeap).shared_heaps, Totals { pool_idle: 256, unknown_known_capacity: 256, ..Totals::default() });
}

#[test]
fn cached_scratch_idle_does_not_return_allocator_lease() {
    let recorder = Recorder::<20>::new();
    step(&recorder, &[heap(), cut(OLD, 64)]);
    let resource = ResourceId(2);
    bind(&recorder, resource, Owner::Scratch, OLD);
    assert!(recorder.record(1, 11, &[Event::LogicalIdle { resource, idle: true }]));
    let ledger = Ledger::replay(&recorder.snapshot());
    assert_eq!(ledger.leases[&OLD].phase, LeasePhase::CheckedOut);
    assert_eq!(ledger.lease_state(OLD), State::PoolIdle);
    assert_eq!(ledger.totals(Owner::SharedHeap).shared_heaps.pool_idle, 256);
    assert!(recorder.record(1, 12, &[Event::LogicalIdle { resource, idle: false }]));
    assert_eq!(Ledger::replay(&recorder.snapshot()).lease_state(OLD), State::Active);
}

#[test]
fn pooled_list_hold_does_not_imply_native_release_after_fence() {
    let recorder = Recorder::<32>::new();
    let resource = ResourceId(2);
    let recording = RecordingId { list: 3, generation: 4 };
    let point = FencePoint { fence: 1, value: 9 };
    step(&recorder, &[heap(), cut(OLD, 0)]);
    bind(&recorder, resource, Owner::RegisteredMirror, OLD);
    assert!(recorder.record(1, 11, &[
        Event::Recording(RecordingEvent::Started(recording)),
        Event::HoldAdded { resource, holder: recording.holder() },
        Event::Recording(RecordingEvent::Closed(recording)),
        Event::Recording(RecordingEvent::Submitted { submission: 5, recording, point }),
        Event::HoldRemoved { resource, holder: Holder::Owner },
    ]));
    let ledger = Ledger::replay(&recorder.snapshot());
    assert!(!ledger.tainted());
    assert_eq!(ledger.totals(Owner::SharedHeap).shared_heaps.list_held, 64);

    assert!(recorder.record(1, 12, &[
        Event::Recording(RecordingEvent::FenceReached { submission: 5, point }),
        Event::Recording(RecordingEvent::SubmissionFinished { submission: 5 }),
    ]));
    assert_eq!(Ledger::replay(&recorder.snapshot()).lease_state(OLD), State::ListHeld);
    assert!(recorder.record(1, 13, &[
        Event::Recording(RecordingEvent::ReleaseStarted(recording)),
        Event::Recording(RecordingEvent::Released(recording)),
    ]));
    assert_eq!(Ledger::replay(&recorder.snapshot()).lease_state(OLD), State::Retired);

    step(&recorder, &[PoolEvent::Unbound { lease: OLD, resource, side: Side::Primary }]);
    let ledger = Ledger::replay(&recorder.snapshot());
    assert!(!ledger.tainted());
    assert_eq!(ledger.lease_state(OLD), State::Unknown);
    assert_eq!(ledger.backings[&PARENT].released_ticks, None);
}

#[test]
fn overlap_and_early_return_make_the_prefix_unknown() {
    for bad in [cut(NEXT, 32), PoolEvent::Returned(OLD)] {
        let recorder = Recorder::<10>::new();
        step(&recorder, &[heap(), cut(OLD, 0), bad]);
        let ledger = Ledger::replay(&recorder.snapshot());
        assert!(ledger.tainted());
        assert_eq!(ledger.totals(Owner::SharedHeap).shared_heaps.unknown_known_capacity, 256);
    }
}

#[test]
fn failed_native_association_remains_reserved_with_unknown_extent() {
    let recorder = Recorder::<10>::new();
    step(&recorder, &[heap(), cut(OLD, 0), PoolEvent::Unobserved(OLD)]);
    let ledger = Ledger::replay(&recorder.snapshot());
    assert!(!ledger.tainted());
    assert_eq!(ledger.lease_state(OLD), State::Unknown);
    assert_eq!(ledger.totals(Owner::SharedHeap).shared_heaps, Totals {
        unknown_known_capacity: 64, pool_idle: 192, ..Totals::default()
    });
}


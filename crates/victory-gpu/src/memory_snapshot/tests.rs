use super::*;
use std::sync::Barrier;

const BACKING: BackingId = BackingId(1);
const OWNER: Owner = Owner::RegisteredMirror;
const CAPACITY: Capacity = Capacity {
    bytes: 65536,
    kind: CapacityKind::PrivateCommit,
};

fn backing(id: BackingId) -> [Event; 2] {
    [
        Event::BackingCreated {
            id,
            owner: OWNER,
            all_holds_observed: true,
        },
        Event::CapacityConfirmed {
            id,
            capacity: CAPACITY,
        },
    ]
}

fn logical(resource: ResourceId, id: BackingId, holder: Holder) -> [Event; 3] {
    [
        Event::LogicalCreated {
            id: resource,
            owner: OWNER,
            logical_bytes: Some(333),
            wrapper_serial: resource.0,
        },
        Event::Related {
            resource,
            side: Side::Primary,
            backing: id,
        },
        Event::HoldAdded { resource, holder },
    ]
}

fn end(resource: ResourceId, id: BackingId, holder: Holder) -> [Event; 3] {
    [
        Event::HoldRemoved { resource, holder },
        Event::Unrelated {
            resource,
            side: Side::Primary,
            backing: id,
        },
        Event::LogicalEnded { resource },
    ]
}

fn current<const N: usize>(recorder: &Recorder<N>) -> Ledger {
    Ledger::replay(&recorder.snapshot())
}

#[test]
fn dedicated_backing_capacity_is_distinct_from_logical_length() {
    let recorder = Recorder::<20>::new();
    let resource = ResourceId(7);
    assert!(recorder.record(1, 1, &backing(BACKING)));
    assert!(recorder.record(1, 2, &logical(resource, BACKING, Holder::Owner)));
    let active = current(&recorder);
    assert_eq!(active.resources[&resource].logical_bytes, Some(333));
    assert_eq!(active.totals(OWNER).private_commit.active, 65536);
    assert!(recorder.record(1, 3, &end(resource, BACKING, Holder::Owner)));
    assert_eq!(current(&recorder).state(BACKING), State::Unknown);
    assert!(recorder.record(1, 4, &[Event::BackingReleased { id: BACKING }]));
    let released = current(&recorder);
    assert!(!released.tainted());
    assert_eq!(released.state(BACKING), State::Released);
    assert_eq!(released.backings[&BACKING].released_ticks, Some(4));
    assert_eq!(released.totals(OWNER), OwnerTotals::default());
}

#[test]
fn shared_backing_counts_once_across_two_wrappers_and_two_sides() {
    let recorder = Recorder::<24>::new();
    let first = ResourceId(7);
    let second = ResourceId(8);
    assert!(recorder.record(1, 1, &backing(BACKING)));
    assert!(recorder.record(1, 2, &logical(first, BACKING, Holder::Owner)));
    assert!(recorder.record(2, 3, &logical(second, BACKING, Holder::Owner)));
    assert!(recorder.record(
        2,
        4,
        &[Event::Related {
            resource: second,
            side: Side::CpuMirror,
            backing: BACKING
        }]
    ));
    assert_eq!(
        current(&recorder).totals(OWNER).private_commit.active,
        65536
    );
    assert!(recorder.record(1, 5, &end(first, BACKING, Holder::Owner)));
    assert!(recorder.record(
        2,
        6,
        &[Event::Unrelated {
            resource: second,
            side: Side::Primary,
            backing: BACKING
        }]
    ));
    let ledger = current(&recorder);
    assert!(!ledger.tainted());
    assert_eq!(ledger.state(BACKING), State::Active);
    assert_eq!(ledger.totals(OWNER).private_commit.active, 65536);
}

#[test]
fn recording_holds_from_active_threads_overlap_without_counting_backing_twice() {
    let recorder = Recorder::<24>::new();
    let gate = Mutex::new(());
    let both_held = Barrier::new(3);
    let checked = Barrier::new(3);
    assert!(recorder.record(1, 1, &backing(BACKING)));
    std::thread::scope(|scope| {
        for thread in [2, 3] {
            let (recorder, gate, both_held, checked) = (&recorder, &gate, &both_held, &checked);
            scope.spawn(move || {
                let resource = ResourceId(thread + 10);
                let holder = Holder::Recording {
                    list: thread,
                    generation: 1,
                };
                {
                    let _ordered = gate.lock().unwrap();
                    assert!(recorder.record(thread, 2, &logical(resource, BACKING, holder)));
                }
                both_held.wait();
                checked.wait();
                let _ordered = gate.lock().unwrap();
                assert!(recorder.record(thread, 4, &end(resource, BACKING, holder)));
            });
        }
        both_held.wait();
        let ledger = current(&recorder);
        let state = ledger.state(BACKING);
        let total = ledger.totals(OWNER).private_commit.list_held;
        checked.wait();
        assert_eq!(state, State::ListHeld);
        assert_eq!(total, 65536);
    });
    let journal = recorder.snapshot();
    assert!(journal.records.iter().any(|record| record.thread == 2));
    assert!(journal.records.iter().any(|record| record.thread == 3));
    assert!(!current(&recorder).tainted());
    assert_eq!(current(&recorder).state(BACKING), State::Unknown);
}

#[test]
fn retired_backing_can_still_have_a_recording_reference() {
    let recorder = Recorder::<20>::new();
    let resource = ResourceId(7);
    let list = Holder::Recording {
        list: 4,
        generation: 3,
    };
    assert!(recorder.record(1, 1, &backing(BACKING)));
    assert!(recorder.record(1, 2, &logical(resource, BACKING, Holder::Owner)));
    assert!(recorder.record(
        2,
        3,
        &[Event::HoldAdded {
            resource,
            holder: list
        }]
    ));
    assert!(recorder.record(
        1,
        4,
        &[
            Event::HoldRemoved {
                resource,
                holder: Holder::Owner
            },
            Event::Retired { id: BACKING }
        ]
    ));
    let ledger = current(&recorder);
    assert_eq!(ledger.state(BACKING), State::Retired);
    assert_eq!(ledger.totals(OWNER).private_commit.retired, 65536);
    assert!(ledger.resources[&resource].holds.contains(&list));
}

#[test]
fn full_or_contended_recorder_marks_even_a_previously_active_backing_unknown() {
    let recorder = Recorder::<5>::new();
    let resource = ResourceId(7);
    assert!(recorder.record(1, 1, &backing(BACKING)));
    assert!(recorder.record(1, 2, &logical(resource, BACKING, Holder::Owner)));
    {
        let _guard = recorder.log.lock().unwrap();
        assert!(!recorder.record(2, 3, &[Event::Retired { id: BACKING }]));
    }
    assert!(!recorder.record(1, 4, &end(resource, BACKING, Holder::Owner)));
    let journal = recorder.snapshot();
    assert_eq!(journal.lost_records, 4);
    assert_eq!(journal.records.len(), 5);
    let ledger = Ledger::replay(&journal);
    assert!(ledger.tainted());
    assert_eq!(ledger.state(BACKING), State::Unknown);
    assert_eq!(
        ledger.totals(OWNER).private_commit.unknown_known_capacity,
        65536
    );
    assert_eq!(ledger.totals(OWNER).private_commit.active, 0);
}

#[test]
fn duplicated_records_and_release_evidence_do_not_change_totals() {
    let recorder = Recorder::<12>::new();
    assert!(recorder.record(1, 1, &backing(BACKING)));
    assert!(recorder.record(1, 2, &[Event::BackingReleased { id: BACKING }]));
    assert!(recorder.record(1, 4, &[Event::BackingReleased { id: BACKING }]));
    let mut journal = recorder.snapshot();
    journal.records.extend(journal.records.clone());
    journal.records.reverse();
    let ledger = Ledger::replay(&journal);
    assert!(!ledger.tainted());
    assert_eq!(ledger.backings.len(), 1);
    assert_eq!(ledger.backings[&BACKING].released_ticks, Some(2));
    assert_eq!(ledger.totals(OWNER), OwnerTotals::default());
}

#[test]
fn release_before_last_relation_is_an_error() {
    let recorder = Recorder::<16>::new();
    assert!(recorder.record(1, 1, &backing(BACKING)));
    assert!(recorder.record(1, 2, &logical(ResourceId(7), BACKING, Holder::Owner)));
    assert!(recorder.record(2, 3, &[Event::BackingReleased { id: BACKING }]));
    let ledger = current(&recorder);
    assert_eq!(ledger.transition_errors, 1);
    assert_eq!(ledger.state(BACKING), State::Unknown);
    assert_eq!(ledger.backings[&BACKING].released_ticks, None);
}

#[test]
fn wrapper_shutdown_never_implies_native_release_and_does_not_leave_active_bytes() {
    let recorder = Recorder::<16>::new();
    let resource = ResourceId(7);
    assert!(recorder.record(1, 1, &backing(BACKING)));
    assert!(recorder.record(1, 2, &logical(resource, BACKING, Holder::Owner)));
    assert!(recorder.record(1, 3, &end(resource, BACKING, Holder::Owner)));
    assert!(recorder.record(1, 4, &[Event::EndUnobserved { id: BACKING }]));
    let ledger = current(&recorder);
    assert!(!ledger.tainted());
    assert_eq!(ledger.resources[&resource].ended_ticks, Some(3));
    assert_eq!(ledger.backings[&BACKING].released_ticks, None);
    assert_eq!(ledger.state(BACKING), State::Unknown);
    assert_eq!(ledger.totals(OWNER).private_commit.active, 0);
}

#[test]
fn sealing_a_capture_keeps_open_backings_unknown_and_preserves_confirmed_releases() {
    let recorder = Recorder::<16>::new();
    let released = BackingId(2);
    assert!(recorder.record(1, 1, &backing(BACKING)));
    assert!(recorder.record(1, 2, &logical(ResourceId(7), BACKING, Holder::Owner)));
    assert!(recorder.record(1, 3, &backing(released)));
    assert!(recorder.record(1, 4, &[Event::BackingReleased { id: released }]));
    let ledger = Ledger::replay(&recorder.snapshot().seal());
    assert!(!ledger.tainted());
    assert_eq!(ledger.state(BACKING), State::Unknown);
    assert_eq!(ledger.state(released), State::Released);
    assert_eq!(ledger.totals(OWNER).private_commit.active, 0);
}

#[test]
fn pool_return_keeps_capacity_and_checkout_preserves_backing_id() {
    let recorder = Recorder::<20>::new();
    let resource = ResourceId(7);
    assert!(recorder.record(1, 1, &backing(BACKING)));
    assert!(recorder.record(
        1,
        2,
        &[
            Event::Retired { id: BACKING },
            Event::PoolReady { id: BACKING }
        ]
    ));
    assert_eq!(
        current(&recorder).totals(OWNER).private_commit.pool_idle,
        65536
    );
    assert!(recorder.record(1, 3, &[Event::CheckedOut { id: BACKING }]));
    assert!(recorder.record(1, 4, &logical(resource, BACKING, Holder::Owner)));
    let ledger = current(&recorder);
    assert!(!ledger.tainted());
    assert_eq!(ledger.backings.len(), 1);
    assert_eq!(ledger.totals(OWNER).private_commit.active, 65536);
}

#[test]
fn a_missing_tail_is_detected_by_the_published_watermark() {
    let recorder = Recorder::<8>::new();
    assert!(recorder.record(1, 1, &backing(BACKING)));
    let mut journal = recorder.snapshot();
    journal.records.pop();
    let ledger = Ledger::replay(&journal);
    assert_eq!(ledger.sequence_errors, 1);
    assert_eq!(ledger.state(BACKING), State::Unknown);
}

#[test]
fn partial_hold_coverage_and_unresolved_side_remain_visible() {
    let recorder = Recorder::<16>::new();
    let resource = ResourceId(7);
    let list = Holder::Recording {
        list: 10,
        generation: 3,
    };
    assert!(recorder.record(
        1,
        1,
        &[
            Event::BackingCreated {
                id: BACKING,
                owner: OWNER,
                all_holds_observed: false
            },
            Event::CapacityConfirmed {
                id: BACKING,
                capacity: CAPACITY
            },
        ]
    ));
    assert!(recorder.record(1, 2, &logical(resource, BACKING, list)));
    assert!(recorder.record(
        2,
        3,
        &[Event::Unresolved {
            resource,
            side: Side::CpuMirror
        }]
    ));
    let ledger = current(&recorder);
    assert!(!ledger.tainted());
    assert_eq!(ledger.state(BACKING), State::Unknown);
    assert_eq!(ledger.totals(OWNER).unresolved_logical_sides, 1);
    assert_eq!(
        ledger.totals(OWNER).private_commit.unknown_known_capacity,
        65536
    );
}

#[test]
fn fixed_buffer_layout() {
    use std::mem::size_of;
    let size = size_of::<Recorder<16_384>>();
    eprintln!(
        "record={} slot={} recorder={size}",
        size_of::<Record>(),
        size_of::<Option<Record>>()
    );
    assert!(size <= (2 << 20));
    #[cfg(all(windows, feature = "diagnostics"))]
    eprintln!(
        "observation_option={} backing_option={}",
        size_of::<Option<runtime::Observation>>(),
        size_of::<Option<BackingId>>()
    );
}

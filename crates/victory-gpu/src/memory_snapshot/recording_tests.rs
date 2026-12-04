use super::*;

const BACKING: BackingId = BackingId(1);
const FIRST: ResourceId = ResourceId(1);
const SECOND: ResourceId = ResourceId(2);
const A: RecordingId = RecordingId {
    list: 10,
    generation: 1,
};
const B: RecordingId = RecordingId {
    list: 11,
    generation: 1,
};
const A_NEXT: RecordingId = RecordingId {
    list: A.list,
    generation: 2,
};
const BYTES: u64 = 65_536;
const POINT: FencePoint = FencePoint {
    fence: 7,
    value: 42,
};

#[derive(Default)]
struct Trace(Journal);

impl Trace {
    fn push(&mut self, event: impl Into<Event>) {
        self.0.published_through += 1;
        let seq = self.0.published_through;
        self.0.records.push(Record {
            sequence: seq,
            ticks: seq,
            thread: 1,
            event: event.into(),
        });
    }

    fn ledger(&self) -> Ledger {
        Ledger::replay(&self.0)
    }

    fn backing() -> Self {
        let mut trace = Self::default();
        trace.push(Event::BackingCreated {
            id: BACKING,
            owner: Owner::RegisteredMirror,
            all_holds_observed: true,
        });
        trace.push(Event::CapacityConfirmed {
            id: BACKING,
            capacity: Capacity {
                bytes: BYTES,
                kind: CapacityKind::PrivateCommit,
            },
        });
        trace
    }

    fn resource(&mut self, id: ResourceId) {
        self.push(Event::LogicalCreated {
            id,
            owner: Owner::RegisteredMirror,
            logical_bytes: Some(333),
            wrapper_serial: id.0,
        });
        self.push(Event::Related {
            resource: id,
            side: Side::CpuMirror,
            backing: BACKING,
        });
    }

    fn recording(&mut self, id: RecordingId, resource: ResourceId) {
        self.push(RecordingEvent::Started(id));
        self.push(Event::HoldAdded {
            resource,
            holder: id.holder(),
        });
        self.push(RecordingEvent::Closed(id));
    }

    fn close_holds(&mut self, id: RecordingId) {
        self.push(RecordingEvent::ReleaseStarted(id));
        self.push(RecordingEvent::Released(id));
    }
}

impl From<RecordingEvent> for Event {
    fn from(value: RecordingEvent) -> Self {
        Self::Recording(value)
    }
}

fn bytes(ledger: &Ledger) -> Totals {
    ledger.totals(Owner::RegisteredMirror).private_commit
}

#[test]
fn recording_submission_fence_and_release_are_distinct() {
    let mut trace = Trace::backing();
    trace.resource(FIRST);
    trace.push(RecordingEvent::Started(A));
    trace.push(Event::HoldAdded {
        resource: FIRST,
        holder: A.holder(),
    });
    let recorded = trace.ledger();
    assert_eq!(recorded.recordings[&A].phase, RecordingPhase::Open);
    assert_eq!(recorded.state(BACKING), State::ListHeld);
    assert_eq!(bytes(&recorded).list_held, u128::from(BYTES));
    trace.push(RecordingEvent::Closed(A));
    assert!(trace.ledger().submissions.is_empty());
    trace.push(RecordingEvent::Submitted {
        submission: 1,
        recording: A,
        point: POINT,
    });
    let in_flight = trace.ledger();
    assert_eq!(in_flight.submissions[&1].recording, A);
    assert_eq!(in_flight.recordings[&A].in_flight, 1);
    assert!(
        in_flight.resources[&FIRST]
            .holds
            .contains(&Holder::Submission(1))
    );
    assert_eq!(bytes(&in_flight).list_held, u128::from(BYTES));
    trace.push(RecordingEvent::FenceReached {
        submission: 1,
        point: POINT,
    });
    let reached = trace.ledger();
    assert_eq!(reached.recordings[&A].in_flight, 0);
    assert!(reached.submissions[&1].fence_reached_ticks.is_some());
    assert_eq!(reached.submissions[&1].finished_ticks, None);
    assert!(
        !reached.resources[&FIRST]
            .holds
            .contains(&Holder::Submission(1))
    );
    assert!(reached.resources[&FIRST].holds.contains(&A.holder()));
    assert_eq!(bytes(&reached).list_held, u128::from(BYTES));
    trace.push(RecordingEvent::SubmissionFinished { submission: 1 });
    trace.push(RecordingEvent::ReleaseStarted(A));
    assert!(trace.ledger().resources[&FIRST].holds.contains(&A.holder()));
    trace.push(RecordingEvent::Released(A));
    let released = trace.ledger();
    assert_eq!(released.recordings[&A].phase, RecordingPhase::Ended);
    assert!(released.submissions[&1].finished_ticks > released.submissions[&1].fence_reached_ticks);
    assert!(released.resources[&FIRST].holds.is_empty());
    assert_eq!(released.state(BACKING), State::Unknown);
    assert_eq!(bytes(&released).unknown_known_capacity, u128::from(BYTES));
    assert_eq!(released.backings[&BACKING].released_ticks, None);
    assert!(!released.tainted());
}

#[test]
fn completed_fence_only_ends_its_submission_and_other_list_still_holds_bytes() {
    let mut trace = Trace::backing();
    trace.resource(FIRST);
    trace.resource(SECOND);
    trace.recording(A, FIRST);
    trace.recording(B, SECOND);
    // A later value on the same native fence could imply an earlier one
    // ran. The phase-two wire only claims each explicitly joined wait.
    let next = FencePoint {
        value: POINT.value + 1,
        ..POINT
    };
    trace.push(RecordingEvent::Submitted {
        submission: 1,
        recording: A,
        point: POINT,
    });
    trace.push(RecordingEvent::Submitted {
        submission: 2,
        recording: B,
        point: next,
    });
    trace.push(RecordingEvent::FenceReached {
        submission: 1,
        point: POINT,
    });
    trace.push(RecordingEvent::SubmissionFinished { submission: 1 });
    trace.close_holds(A);
    let ledger = trace.ledger();
    assert!(ledger.resources[&FIRST].holds.is_empty());
    assert!(ledger.resources[&SECOND].holds.contains(&B.holder()));
    assert!(
        ledger.resources[&SECOND]
            .holds
            .contains(&Holder::Submission(2))
    );
    assert_eq!(ledger.submissions[&2].fence_reached_ticks, None);
    assert_eq!(bytes(&ledger).list_held, u128::from(BYTES));
    assert!(!ledger.tainted());
}

#[test]
fn reset_isolates_recording_generations_and_resubmission_needs_a_new_occurrence() {
    let mut trace = Trace::backing();
    trace.resource(FIRST);
    trace.resource(SECOND);
    trace.recording(A, FIRST);
    for submission in [1, 2] {
        let point = FencePoint {
            value: POINT.value + submission,
            ..POINT
        };
        trace.push(RecordingEvent::Submitted {
            submission,
            recording: A,
            point,
        });
        trace.push(RecordingEvent::FenceReached { submission, point });
        trace.push(RecordingEvent::SubmissionFinished { submission });
    }
    trace.close_holds(A);
    trace.recording(A_NEXT, SECOND);
    let point = FencePoint {
        value: 100,
        ..POINT
    };
    trace.push(RecordingEvent::Submitted {
        submission: 3,
        recording: A_NEXT,
        point,
    });
    let ledger = trace.ledger();
    assert_eq!(ledger.recordings[&A].phase, RecordingPhase::Ended);
    assert_eq!(ledger.recordings[&A_NEXT].in_flight, 1);
    assert_eq!(ledger.submissions[&2].recording, A);
    assert_eq!(ledger.submissions[&3].recording, A_NEXT);
    assert!(ledger.resources[&FIRST].holds.is_empty());
    assert!(
        ledger.resources[&SECOND]
            .holds
            .contains(&Holder::Submission(3))
    );
    assert_eq!(bytes(&ledger).list_held, u128::from(BYTES));
    assert!(!ledger.tainted());
}

#[test]
fn a_release_or_submission_finish_before_the_wait_is_invalid() {
    for event in [
        RecordingEvent::ReleaseStarted(A),
        RecordingEvent::SubmissionFinished { submission: 1 },
    ] {
        let mut trace = Trace::backing();
        trace.resource(FIRST);
        trace.recording(A, FIRST);
        trace.push(RecordingEvent::Submitted {
            submission: 1,
            recording: A,
            point: POINT,
        });
        trace.push(event);
        let ledger = trace.ledger();
        assert!(ledger.tainted());
        assert!(
            ledger.resources[&FIRST]
                .holds
                .contains(&Holder::Submission(1))
        );
        assert_eq!(ledger.state(BACKING), State::Unknown);
        assert_eq!(bytes(&ledger).unknown_known_capacity, u128::from(BYTES));
    }
}

#[test]
fn a_missing_wrong_or_conflicting_completion_is_never_promoted_to_evidence() {
    let trace_with_wait = || {
        let mut trace = Trace::backing();
        trace.resource(FIRST);
        trace.recording(A, FIRST);
        trace.push(RecordingEvent::Submitted {
            submission: 1,
            recording: A,
            point: POINT,
        });
        trace
    };
    for point in [
        FencePoint {
            fence: POINT.fence + 1,
            ..POINT
        },
        FencePoint {
            value: POINT.value + 1,
            ..POINT
        },
    ] {
        let mut trace = trace_with_wait();
        trace.push(RecordingEvent::FenceReached {
            submission: 1,
            point,
        });
        let ledger = trace.ledger();
        assert!(ledger.tainted());
        assert_eq!(ledger.submissions[&1].fence_reached_ticks, None);
        assert_eq!(bytes(&ledger).list_held, 0);
    }

    let mut trace = trace_with_wait();
    trace.push(RecordingEvent::FenceReached {
        submission: 1,
        point: POINT,
    });
    trace.push(RecordingEvent::SubmissionFinished { submission: 1 });
    // Same event ID is a transport replay. Same event ID with a conflicting
    // payload is corruption. Missing event at the original sequence is loss.
    let completion = trace.0.records[trace.0.records.len() - 2];
    trace.0.records.push(completion);
    assert!(!trace.ledger().tainted());
    trace.0.records.push(Record {
        event: RecordingEvent::UnsupportedSubmission(A).into(),
        ..completion
    });
    assert!(trace.ledger().tainted());
    trace
        .0
        .records
        .retain(|record| record.sequence != completion.sequence);
    let missing = trace.ledger();
    assert!(missing.tainted());
    assert_eq!(missing.submissions[&1].fence_reached_ticks, None);
    assert!(
        missing.resources[&FIRST]
            .holds
            .contains(&Holder::Submission(1))
    );
    assert_eq!(bytes(&missing).unknown_known_capacity, u128::from(BYTES));
}

#[test]
fn last_shadow_reference_can_drop_inside_real_recording_clear() {
    let mut trace = Trace::backing();
    trace.resource(FIRST);
    trace.recording(A, FIRST);
    trace.push(Event::Retired { id: BACKING });
    assert_eq!(bytes(&trace.ledger()).retired, u128::from(BYTES));
    trace.push(RecordingEvent::ReleaseStarted(A));
    trace.push(Event::Unrelated {
        resource: FIRST,
        side: Side::CpuMirror,
        backing: BACKING,
    });
    trace.push(Event::LogicalEnded { resource: FIRST });
    trace.push(Event::BackingReleased { id: BACKING });
    trace.push(RecordingEvent::Released(A));
    let ledger = trace.ledger();
    assert!(!ledger.tainted());
    assert_eq!(ledger.state(BACKING), State::Released);
    assert_eq!(bytes(&ledger), Totals::default());
}

#[test]
fn fence_does_not_remove_registry_hold_or_confirm_native_release() {
    let mut trace = Trace::backing();
    trace.resource(FIRST);
    trace.push(Event::HoldAdded {
        resource: FIRST,
        holder: Holder::Owner,
    });
    trace.recording(A, FIRST);
    trace.push(RecordingEvent::Submitted {
        submission: 1,
        recording: A,
        point: POINT,
    });
    trace.push(RecordingEvent::FenceReached {
        submission: 1,
        point: POINT,
    });
    trace.push(RecordingEvent::SubmissionFinished { submission: 1 });
    trace.close_holds(A);
    let held = trace.ledger();
    assert_eq!(held.state(BACKING), State::Active);
    assert_eq!(bytes(&held).active, u128::from(BYTES));
    assert_eq!(held.backings[&BACKING].released_ticks, None);
    trace.push(Event::HoldRemoved {
        resource: FIRST,
        holder: Holder::Owner,
    });
    trace.push(Event::Unrelated {
        resource: FIRST,
        side: Side::CpuMirror,
        backing: BACKING,
    });
    trace.push(Event::LogicalEnded { resource: FIRST });
    trace.push(Event::EndUnobserved { id: BACKING });
    let ledger = trace.ledger();
    assert_eq!(ledger.state(BACKING), State::Unknown);
    assert_eq!(bytes(&ledger).unknown_known_capacity, u128::from(BYTES));
    assert_eq!(ledger.backings[&BACKING].released_ticks, None);
    assert!(!ledger.tainted());
}

#[test]
fn unsupported_dispatch_is_explicit_coverage_loss() {
    let mut trace = Trace::backing();
    trace.resource(FIRST);
    trace.recording(A, FIRST);
    trace.push(RecordingEvent::UnsupportedSubmission(A));
    let ledger = trace.ledger();
    assert!(ledger.tainted());
    assert!(ledger.unsupported_recordings.contains(&A));
    assert!(ledger.submissions.is_empty());
    assert_eq!(bytes(&ledger).unknown_known_capacity, u128::from(BYTES));
}

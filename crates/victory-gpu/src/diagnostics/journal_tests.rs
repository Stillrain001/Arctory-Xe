use super::*;
use super::super::snapshot::SnapshotDecodeError;
use std::collections::HashSet;
use std::sync::Barrier;
use std::sync::mpsc;
use std::thread;

fn record(producer: &mut Producer) -> Result<EventId, PublishError> {
    producer.record(EventKind::OBJECT_CREATED, None, None)
}

fn event_ids(snapshot: &JournalSnapshot) -> Vec<EventId> {
    snapshot.threads.iter().flat_map(|row| row.events.iter().map(DiagnosticEvent::id)).collect()
}

#[test]
fn snapshot_preserves_events_and_drain_consumes_them_in_fifo_order() {
    let journal = Journal::new(1, 2).unwrap();
    let mut owner = journal.register_current(Some(12)).unwrap();
    let first = record(&mut owner).unwrap();
    let second = record(&mut owner).unwrap();
    assert_eq!(event_ids(&journal.snapshot()), [first, second]);
    assert_eq!(event_ids(&journal.drain()), [first, second]);
    assert!(event_ids(&journal.drain()).is_empty());

    let third = owner.record(EventKind::OBJECT_CREATED, None, Some(first)).unwrap();
    let drained = journal.drain();
    assert_eq!(event_ids(&drained), [third]);
    assert_eq!(drained.threads[0].events[0].related, Some(first));
}

#[test]
fn full_channel_counts_losses_and_preserves_unread_events() {
    let journal = Journal::new(1, 1).unwrap();
    let mut owner = journal.register_current(None).unwrap();
    let first = record(&mut owner).unwrap();
    assert_eq!(record(&mut owner), Err(PublishError::Full));
    assert_eq!(record(&mut owner), Err(PublishError::Full));
    let snapshot = journal.drain();
    assert_eq!(event_ids(&snapshot), [first]);
    assert_eq!(snapshot.threads[0].dropped_full, 2);

    let second = record(&mut owner).unwrap();
    drop(owner);
    let drained = journal.drain();
    assert_eq!(event_ids(&drained), [second]);
    assert!(drained.threads[0].exited);
    assert_eq!(drained.threads[0].dropped_full, 2);
    assert_eq!(drained.reclaimed_threads, 0);
    assert_eq!(journal.snapshot().reclaimed_full_drops, 2);
}

#[test]
fn recycled_channel_distinguishes_threads_with_the_same_os_tid() {
    let journal = Journal::new(1, 2).unwrap();
    let (first, old_event) = thread::scope(|scope| {
        scope.spawn(|| {
            let mut owner = journal.register_current(Some(88)).unwrap();
            (owner.thread(), record(&mut owner).unwrap())
        }).join().unwrap()
    });

    assert!(matches!(journal.register_current(Some(88)), Err(RegisterError::NoFreeChannel)));
    let old = journal.drain();
    assert_eq!(old.rejected_registrations, 1);
    assert_eq!(old.threads[0].thread, first);
    assert!(old.threads[0].exited);
    assert_eq!(event_ids(&old), [old_event]);

    let next = journal.register_current(Some(88)).unwrap();
    assert_ne!(first.id, next.thread().id);
    assert_eq!(first.os_tid, next.thread().os_tid);
    assert_eq!(journal.snapshot().reclaimed_threads, 1);
    assert!(event_ids(&journal.snapshot()).is_empty());
}

#[test]
fn consumer_does_not_read_a_partly_written_reservation() {
    let journal = Journal::new(1, 2).unwrap();
    let mut owner = journal.register_current(None).unwrap();
    let first = record(&mut owner).unwrap();
    let channel = owner.channel();
    let pos = channel.reserve().unwrap();
    // An interrupted writer has changed only the first word.
    channel.slot(pos).0[0].store(u64::MAX, Relaxed);
    assert_eq!(event_ids(&journal.drain()), [first]);
    assert!(event_ids(&journal.snapshot()).is_empty());
    let event = DiagnosticEvent::new(EventKind::OBJECT_CREATED, Timestamp::now(), owner.thread.id, None, None).unwrap();
    channel.slot(pos).write(event);
    channel.commit(pos).unwrap();
    assert_eq!(event_ids(&journal.drain()), [event.id()]);
}

#[test]
fn freeze_keeps_unread_events_without_waiting_for_an_inflight_writer() {
    let journal = Journal::new(1, 4).unwrap();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    thread::scope(|scope| {
        let journal = &journal;
        let writer = scope.spawn(move || {
            let mut owner = journal.register_current(Some(7)).unwrap();
            let first = record(&mut owner).unwrap();
            let second = record(&mut owner).unwrap();
            let channel = owner.channel();
            let pos = channel.reserve().unwrap();
            let event = DiagnosticEvent::new(EventKind::OBJECT_CREATED, Timestamp::now(), owner.thread.id, None, None).unwrap();
            channel.slot(pos).write(event);
            ready_tx.send([first, second]).unwrap();
            resume_rx.recv().unwrap();
            assert_eq!(channel.commit(pos), Err(PublishError::Frozen));
            assert_eq!(record(&mut owner), Err(PublishError::Frozen));
        });
        let expected = ready_rx.recv().unwrap();
        // Holding the cold-path mutex must not block the freeze operation.
        let registry = journal.0.registry.lock().unwrap();
        journal.freeze();
        drop(registry);
        let frozen = journal.snapshot();
        resume_tx.send(()).unwrap();
        writer.join().unwrap();
        assert!(frozen.frozen);
        assert!(frozen.threads[0].incomplete_at_freeze);
        assert_eq!(event_ids(&frozen), expected);
        assert!(matches!(journal.register_current(None), Err(RegisterError::Frozen)));
        assert_eq!(event_ids(&journal.drain()), expected);
        assert_eq!(journal.snapshot().reclaimed_incomplete, 1);
    });
}

#[test]
fn freeze_keeps_full_loss_counts_stable_and_rejects_new_events() {
    let journal = Journal::new(1, 1).unwrap();
    let mut owner = journal.register_current(None).unwrap();
    let first = record(&mut owner).unwrap();
    assert_eq!(record(&mut owner), Err(PublishError::Full));
    journal.freeze();
    journal.freeze();
    assert_eq!(record(&mut owner), Err(PublishError::Frozen));
    assert_eq!(owner.channel().count_full(), Err(PublishError::Frozen));
    let snapshot = journal.snapshot();
    assert_eq!(event_ids(&snapshot), [first]);
    assert_eq!(snapshot.threads[0].dropped_full, 1);
    assert!(!snapshot.threads[0].incomplete_at_freeze);
}

#[test]
fn concurrent_producers_publish_unique_ids_and_keep_each_fifo_order() {
    const WORKERS: usize = 4;
    const PER_WORKER: usize = 1024;
    let journal = Journal::new(WORKERS as u32, PER_WORKER as u32).unwrap();
    let start = Barrier::new(WORKERS);
    thread::scope(|scope| {
        let workers: Vec<_> = (0..WORKERS).map(|tid| {
            let journal = &journal;
            let start = &start;
            scope.spawn(move || {
                let mut owner = journal.register_current(Some(tid as u32)).unwrap();
                start.wait();
                for _ in 0..PER_WORKER {
                    record(&mut owner).unwrap();
                }
            })
        }).collect();

        let mut seen = HashSet::new();
        let mut previous = std::collections::HashMap::new();
        let mut count = 0;
        let mut check = |snapshot: JournalSnapshot| {
            for row in snapshot.threads {
                for event in row.events {
                    assert_eq!(event.thread, row.thread.id);
                    if let Some(prev) = previous.insert(event.thread, event.id()) {
                        assert!(prev < event.id());
                    }
                    assert!(seen.insert(event.id()));
                    count += 1;
                }
            }
        };
        while workers.iter().any(|worker| !worker.is_finished()) {
            check(journal.drain());
            thread::yield_now();
        }
        for worker in workers {
            worker.join().unwrap();
        }
        check(journal.drain());
        assert_eq!(count, WORKERS * PER_WORKER);
        assert_eq!(journal.snapshot().reclaimed_threads, WORKERS as u64);
    });
}

#[test]
fn ids_do_not_imply_cross_thread_publication_order() {
    let journal = Journal::new(2, 2).unwrap();
    let (reserved_tx, reserved_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    thread::scope(|scope| {
        let journal = &journal;
        let early = scope.spawn(move || {
            let owner = journal.register_current(Some(1)).unwrap();
            let channel = owner.channel();
            let pos = channel.reserve().unwrap();
            let event = DiagnosticEvent::new(EventKind::OBJECT_CREATED, Timestamp::now(), owner.thread.id, None, None).unwrap();
            channel.slot(pos).write(event);
            reserved_tx.send(event.id()).unwrap();
            resume_rx.recv().unwrap();
            channel.commit(pos).unwrap();
        });
        let smaller = reserved_rx.recv().unwrap();
        let mut later = journal.register_current(Some(2)).unwrap();
        let larger = record(&mut later).unwrap();
        let first_observed = event_ids(&journal.drain());
        resume_tx.send(()).unwrap();
        early.join().unwrap();
        assert!(smaller < larger);
        assert_eq!(first_observed, [larger]);
        assert_eq!(event_ids(&journal.drain()), [smaller]);
    });
}

#[test]
fn snapshot_wire_round_trips_committed_events_threads_and_losses() {
    let journal = Journal::new(2, 1).unwrap();
    let mut retired = journal.register_current(None).unwrap();
    record(&mut retired).unwrap();
    assert_eq!(record(&mut retired), Err(PublishError::Full));
    drop(retired);
    let _ = journal.drain();

    let mut owner = journal.register_current(Some(0)).unwrap();
    let other = journal.register_current(None).unwrap();
    assert!(matches!(journal.register_current(None), Err(RegisterError::NoFreeChannel)));
    let first = record(&mut owner).unwrap();
    assert_eq!(record(&mut owner), Err(PublishError::Full));
    let _position = other.channel().reserve().unwrap();
    journal.freeze();
    let snapshot = journal.snapshot();
    assert_eq!(event_ids(&snapshot), [first]);
    assert_eq!(snapshot.reclaimed_threads, 1);
    assert_eq!(snapshot.reclaimed_full_drops, 1);
    assert_eq!(snapshot.rejected_registrations, 1);
    assert!(snapshot.threads[1].incomplete_at_freeze);
    let bytes = snapshot.to_bytes();
    assert_eq!(JournalSnapshot::from_bytes(&bytes), Ok(snapshot));
    assert_eq!(
        JournalSnapshot::from_bytes(&bytes[..bytes.len() - 1]),
        Err(SnapshotDecodeError::Truncated),
    );
    let mut unknown = bytes.clone();
    unknown[8] = 3;
    assert_eq!(JournalSnapshot::from_bytes(&unknown), Err(SnapshotDecodeError::UnsupportedVersion(3)));
    let mut wrong_thread = bytes;
    wrong_thread[56 + 32 + 24..56 + 32 + 32].copy_from_slice(&other.thread().id.get().to_le_bytes());
    assert_eq!(JournalSnapshot::from_bytes(&wrong_thread), Err(SnapshotDecodeError::WrongEventThread));
}

#[test]
fn fifo_positions_wrap_without_skipping_slots() {
    let journal = Journal::new(1, 2).unwrap();
    let mut owner = journal.register_current(None).unwrap();
    owner.channel().head.store(POSITION, Relaxed);
    owner.channel().tail.store(POSITION, Relaxed);
    let first = record(&mut owner).unwrap();
    let second = record(&mut owner).unwrap();
    assert_eq!(record(&mut owner), Err(PublishError::Full));
    assert_eq!(event_ids(&journal.drain()), [first, second]);
}

#[test]
fn invalid_bounded_capacities_are_rejected() {
    for (threads, events) in [(0, 1), (1, 0), (1, 3)] {
        assert!(matches!(Journal::new(threads, events), Err(JournalConfigError::InvalidCapacity)));
    }
}

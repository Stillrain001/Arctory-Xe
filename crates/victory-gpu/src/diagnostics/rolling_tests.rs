use super::*;
use std::collections::HashSet;
use std::sync::Barrier;
use std::thread;

fn record(producer: &mut Producer) -> Result<EventId, PublishError> {
    producer.record(EventKind::OBJECT_CREATED, None, None)
}

fn ids(snapshot: &JournalSnapshot) -> Vec<EventId> {
    snapshot.threads.iter().flat_map(|row| row.events.iter().map(DiagnosticEvent::id)).collect()
}

#[test]
fn rolling_retains_recent_fifo_and_counts_only_undelivered_evictions() {
    let journal = Journal::new_rolling(1, 4).unwrap();
    let mut producer = journal.register_current(Some(9)).unwrap();
    let published: Vec<_> = (0..40).map(|_| record(&mut producer).unwrap()).collect();
    assert_eq!(ids(&journal.snapshot()), published[36..]);
    assert_eq!(ids(&journal.snapshot()), published[36..]);
    let stats = journal.rolling_stats();
    assert_eq!((stats.capacity, stats.retained, stats.overwritten, stats.rejected_full), (4, 4, 36, 0));
    let drained = journal.drain();
    assert_eq!(ids(&drained), published[36..]);
    assert_eq!(JournalSnapshot::from_bytes(&drained.to_bytes()).unwrap(), drained);
    assert!(ids(&journal.drain()).is_empty());
    assert_eq!(journal.rolling_stats().overwritten, 36);
    drop(producer);
    assert_eq!(journal.drain().threads.len(), 1);
    let mut replacement = journal.register_current(Some(9)).unwrap();
    assert_ne!(replacement.thread().id, drained.threads[0].thread.id);
    let id = record(&mut replacement).unwrap();
    assert_eq!(ids(&journal.drain()), [id]);
    assert_eq!(journal.rolling_stats().overwritten, 36);
}

#[test]
fn pending_commit_uses_spare_slot_and_pinned_full_ring_rejects_the_next_writer() {
    let journal = Journal::new_rolling(1, 1).unwrap();
    let mut producer = journal.register_current(None).unwrap();
    let old = record(&mut producer).unwrap();
    let ch = producer.channel();
    let next_position = ch.reserve().unwrap();
    let event = DiagnosticEvent::new(EventKind::OBJECT_CREATED, Timestamp::now(), producer.thread().id, None, None).unwrap();
    let pin = ReadPin::new(&ch.reading);
    let observed = ch.head.load(SeqCst);
    ch.slot(next_position).write(event);
    ch.commit(next_position).unwrap();
    let (start, len, lost) = ch.retained(observed);
    assert_eq!((start, len, lost), (0, 1, 0));
    assert_eq!(ch.slot(start).read().0.id(), old);
    assert_eq!(ch.reserve(), Err(PublishError::Full));
    // Simulate the consumer delivering the old record it already pinned.
    ch.tail.store(observed & POSITION, Release);
    drop(pin);
    assert_eq!(ids(&journal.drain()), [event.id()]);
    let stats = journal.rolling_stats();
    assert_eq!(stats.overwritten, 0);
    assert_eq!(stats.rejected_full, 1);
}

#[test]
fn freeze_winning_over_uncommitted_overwrite_keeps_the_old_event() {
    let journal = Journal::new_rolling(1, 1).unwrap();
    let mut producer = journal.register_current(None).unwrap();
    let old = record(&mut producer).unwrap();
    let ch = producer.channel();
    let pos = ch.reserve().unwrap();
    let event = DiagnosticEvent::new(EventKind::OBJECT_CREATED, Timestamp::now(), producer.thread().id, None, None).unwrap();
    ch.slot(pos).write(event);
    journal.freeze();
    assert_eq!(ch.commit(pos), Err(PublishError::Frozen));
    assert_eq!(record(&mut producer), Err(PublishError::Frozen));
    let snapshot = journal.drain();
    assert!(snapshot.frozen && snapshot.threads[0].incomplete_at_freeze);
    assert_eq!(ids(&snapshot), [old]);
    assert!(ids(&journal.drain()).is_empty());
    assert_eq!(journal.rolling_stats().overwritten, 0);
}

#[test]
fn rolling_positions_do_not_wrap_or_alias() {
    let journal = Journal::new_rolling(1, 1).unwrap();
    let mut owner = journal.register_current(None).unwrap();
    owner.channel().head.store(POSITION - 1, Relaxed);
    owner.channel().tail.store(POSITION - 1, Relaxed);
    let last = record(&mut owner).unwrap();
    assert_eq!(record(&mut owner), Err(PublishError::IdExhausted));
    assert_eq!(ids(&journal.drain()), [last]);
}

#[test]
fn concurrent_rolling_drains_and_previews_account_for_each_publish() {
    const WRITERS: usize = 4;
    const ATTEMPTS: usize = 4000;
    let journal = Journal::new_rolling(WRITERS as u32, 16).unwrap();
    let gate = Barrier::new(WRITERS + 2);
    let mut delivered = HashSet::new();
    let mut last = std::collections::HashMap::new();
    let mut accumulate = |snapshot: JournalSnapshot| {
        for row in snapshot.threads {
            for event in row.events {
                assert!(delivered.insert(event.id()), "a drain exported the same event twice");
                assert!(last.insert(event.thread, event.id()).is_none_or(|old| old < event.id()));
            }
        }
    };
    thread::scope(|s| {
        for tid in 0..WRITERS {
            let journal = &journal;
            let gate = &gate;
            s.spawn(move || {
                let mut producer = journal.register_current(Some(tid as u32)).unwrap();
                gate.wait();
                for i in 0..ATTEMPTS {
                    match producer.record_payload(EventKind::OBJECT_CREATED, None, None, [i as u64, !(i as u64), tid as u64]) {
                        Ok(_) | Err(PublishError::Full) => {}
                        other => panic!("unexpected publish: {other:?}"),
                    }
                }
            });
        }
        s.spawn(|| {
            gate.wait();
            for _ in 0..1200 {
                for row in journal.snapshot().threads {
                    assert!(row.events.len() <= 16);
                    assert!(row.events.windows(2).all(|s| s[0].id() < s[1].id()));
                    for i in 0..row.events.len() {
                        let [pos, check, tid] = row.payload(i).unwrap();
                        assert_eq!(pos, !check);
                        assert_eq!(Some(tid as u32), row.thread.os_tid);
                    }
                }
            }
        });
        gate.wait();
        for _ in 0..1200 { accumulate(journal.drain()); }
    });
    journal.freeze();
    accumulate(journal.drain());
    let stats = journal.rolling_stats();
    assert_eq!(stats.retained, 0);
    assert_eq!(delivered.len() as u64 + stats.overwritten + stats.rejected_full, (WRITERS * ATTEMPTS) as u64);
}

#[test]
#[ignore = "CPU throughput measurement"]
fn rolling_benchmark() {
    use std::hint::black_box;
    use std::time::Instant;

    const PER_THREAD: usize = 300_000;
    for count in [1u32, 4] {
        let journal = Journal::new_rolling(count, 4096).unwrap();
        let gate = Barrier::new(count as usize + 1);
        let done = Barrier::new(count as usize + 1);
        thread::scope(|s| {
            for _ in 0..count {
                s.spawn(|| {
                    let mut producer = journal.register_current(None).unwrap();
                    gate.wait();
                    for _ in 0..PER_THREAD { black_box(record(&mut producer).unwrap()); }
                    done.wait();
                });
            }
            gate.wait();
            let start = Instant::now();
            done.wait();
            println!("rolling publish {count} producer(s): {:.1} aggregate ns/event",
                start.elapsed().as_nanos() as f64 / (PER_THREAD as f64 * f64::from(count)));
        });
        let started = Instant::now();
        let snapshot = journal.snapshot();
        let preview = started.elapsed();
        let started = Instant::now();
        let drain = journal.drain();
        let consume = started.elapsed();
        assert_eq!(ids(&snapshot), ids(&drain));
        println!("rolling {} records: snapshot {:?}, drain {:?}", ids(&snapshot).len(), preview, consume);
    }
}

#[test]
fn rolling_producer_makes_progress_while_registry_is_held() {
    let journal = Journal::new_rolling(1, 2).unwrap();
    let (registered, registration) = std::sync::mpsc::channel();
    let (start, started) = std::sync::mpsc::channel();
    let (complete, completed) = std::sync::mpsc::channel();
    thread::scope(|scope| {
        let writer = &journal;
        scope.spawn(move || {
            let mut producer = writer.register_current(None).unwrap();
            registered.send(()).unwrap();
            started.recv().unwrap();
            for _ in 0..32 { record(&mut producer).unwrap(); }
            let _ = complete.send(());
        });
        registration.recv().unwrap();
        let registry = journal.0.registry.lock().unwrap();
        start.send(()).unwrap();
        let result = completed.recv_timeout(std::time::Duration::from_secs(5));
        drop(registry);
        assert!(result.is_ok(), "producer depended on the held registry");
    });
    assert_eq!(journal.rolling_stats().overwritten, 30);
}

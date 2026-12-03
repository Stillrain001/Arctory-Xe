use super::*;
use super::super::{CommandListIdentity, FenceId, Journal};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

fn issue(
    p: &mut Producer, kind: DirectKind, subject: EventObject, related: Option<EventId>, payload: [u64; 3],
) -> EventId {
    p.direct(kind, Some(subject), related, payload).unwrap()
}

fn api_batch(
    p: &mut Producer, queue: QueueId, lists: &[CommandListRecording], prior: Option<EventId>,
) -> (ExecuteBatchId, EventId) {
    let id = ExecuteBatchId::allocate().unwrap();
    for (i, list) in lists.iter().enumerate() {
        issue(p, DirectKind::ExecuteMember, EventObject::CommandList(*list), None, [id.get(), i as u64, 2]);
    }
    let begin = issue(p, DirectKind::ExecuteBegin, EventObject::Queue(queue), prior, [id.get(), lists.len() as u64, 1]);
    let end = issue(p, DirectKind::ExecuteReturn, EventObject::Queue(queue), Some(begin), [id.get(), 0, 0]);
    (id, end)
}

#[test]
fn dred_name_keeps_distinct_recordings_and_ignores_missing_or_failed_evidence() {
    let journal = Journal::new(1, 32).unwrap();
    let mut producer = journal.register_current(None).unwrap();
    let mut list = CommandListIdentity::allocate().unwrap();
    let first = list.recording();
    let second = list.advance_recording().unwrap();
    let legacy = CommandListIdentity::allocate().unwrap().recording();
    let failed = CommandListIdentity::allocate().unwrap().recording();
    let max_label = CommandListIdentity::allocate().unwrap().recording();
    let named = EventObject::CommandList(first);
    // DRED name zero has a nonzero encoding.
    issue(&mut producer, DirectKind::CommandListCreated, named, None, [0, 1, 1]);
    issue(&mut producer, DirectKind::Closed, named, None, [0, 0, 1]);
    issue(&mut producer, DirectKind::ResetEnd, EventObject::CommandList(second), None, [0, 1, 1]);
    issue(&mut producer, DirectKind::CommandListCreated, EventObject::CommandList(legacy), None, [0, 1, 0]);
    issue(&mut producer, DirectKind::ResetEnd, EventObject::CommandList(failed), None, [0x80070057, 0, 1]);
    issue(&mut producer, DirectKind::Closed, EventObject::CommandList(max_label), None, [0, 0, u64::from(u32::MAX) + 1]);
    let queue = QueueId::allocate().unwrap();
    let batch = ExecuteBatchId::allocate().unwrap();
    let closed = issue(&mut producer, DirectKind::Closed, EventObject::CommandList(second), None, [0, 0, 1]);
    issue(&mut producer, DirectKind::ExecuteMember, EventObject::CommandList(second), Some(closed), [batch.get(), 0, 2]);
    let begin = issue(&mut producer, DirectKind::ExecuteBegin, EventObject::Queue(queue), None, [batch.get(), 1, 1]);
    issue(&mut producer, DirectKind::ExecuteReturn, EventObject::Queue(queue), Some(begin), [batch.get(), VERIFIED_MEMBERS, 0]);
    issue(&mut producer, DirectKind::ExecuteMemberEnd, EventObject::CommandList(second), Some(closed), [batch.get(), 0, 2]);
    let wire = journal.snapshot().to_bytes();
    let snapshot = JournalSnapshot::from_bytes(&wire).unwrap();
    let timeline = DirectTimeline::read(&snapshot);
    assert_eq!(timeline.dred_recordings(0), vec![first, second]);
    assert!(timeline.recording_history(first).verified_submissions.is_empty());
    assert_eq!(timeline.recording_history(second).verified_submissions, [(batch, 0)]);
    assert_eq!(timeline.batches[&batch].queue, Some(queue));
    assert_eq!(timeline.dred_recordings(u32::MAX), vec![max_label]);
    assert!(timeline.dred_recordings(1424).is_empty());
}

#[test]
fn list_create_reset_success_failure_close_and_execute_keep_generations() {
    let journal = Journal::new(1, 32).unwrap();
    let mut p = journal.register_current(Some(19)).unwrap();
    let mut list = CommandListIdentity::allocate().unwrap();
    let other = CommandListIdentity::allocate().unwrap().recording();
    let created = list.recording();
    issue(&mut p, DirectKind::CommandListCreated, EventObject::CommandList(created), None, [0, 1, 0]);
    let open = (created.generation.get() << 2) | 1;
    let attempt = issue(&mut p, DirectKind::ResetBegin, EventObject::CommandList(created), None, [0; 3]);
    assert_eq!(reset_state(open, false), (open, false));
    issue(&mut p, DirectKind::ResetEnd, EventObject::CommandList(created), Some(attempt), [0x80004005, 0, 0]);
    let attempt = issue(&mut p, DirectKind::ResetBegin, EventObject::CommandList(created), None, [0; 3]);
    let generation2 = list.advance_recording().unwrap();
    let (packed, advanced) = reset_state(open, true);
    assert!(advanced);
    assert_eq!(packed >> 2, generation2.generation.get());
    issue(&mut p, DirectKind::ResetEnd, EventObject::CommandList(generation2), Some(attempt), [0, 1, 0]);
    let bad_close = close_state(packed, false);
    assert_eq!(bad_close & 3, 3);
    issue(&mut p, DirectKind::Closed, EventObject::CommandList(generation2), None, [0x80004005, 0, 0]);
    let attempt = issue(&mut p, DirectKind::ResetBegin, EventObject::CommandList(generation2), None, [0; 3]);
    let generation3 = list.advance_recording().unwrap();
    let (packed, advanced) = reset_state(bad_close, true);
    assert!(advanced);
    assert_eq!(packed >> 2, generation3.generation.get());
    issue(&mut p, DirectKind::ResetEnd, EventObject::CommandList(generation3), Some(attempt), [0, 1, 0]);
    assert_eq!(close_state(packed, true) & 3, 2);
    issue(&mut p, DirectKind::Closed, EventObject::CommandList(generation3), None, [0; 3]);
    let (batch, _) = api_batch(&mut p, QueueId::allocate().unwrap(), &[other, generation3], None);
    let snapshot = journal.snapshot();
    let t = DirectTimeline::read(&snapshot);
    let b = &t.batches[&batch];
    assert!(b.complete());
    assert_eq!(b.members[&0].recording, Some(other));
    assert_eq!(b.members[&1].recording, Some(generation3));
    assert_eq!(created.id, generation3.id);
    assert_ne!(other.id, generation3.id);
}

#[test]
fn multiple_batches_link_to_one_signal_while_other_queues_and_fences_stay_distinct() {
    let journal = Journal::new(1, 64).unwrap();
    let mut p = journal.register_current(None).unwrap();
    let queue = QueueId::allocate().unwrap();
    let other = QueueId::allocate().unwrap();
    let fence = FenceId::allocate().unwrap();
    let other_fence = FenceId::allocate().unwrap();
    let list = CommandListIdentity::allocate().unwrap().recording();
    let (first, r1) = api_batch(&mut p, queue, &[list], None);
    let (different, r_other) = api_batch(&mut p, other, &[list], None);
    let (second, r2) = api_batch(&mut p, queue, &[list], Some(r1));
    let sig = issue(&mut p, DirectKind::SignalBegin, EventObject::Fence(fence), Some(r2), [queue.get(), 12, second.get()]);
    issue(&mut p, DirectKind::SignalEnd, EventObject::Fence(fence), Some(sig), [queue.get(), 12, 0]);
    let sig_other = issue(&mut p, DirectKind::SignalBegin, EventObject::Fence(other_fence), Some(r_other), [other.get(), 12, different.get()]);
    issue(&mut p, DirectKind::SignalEnd, EventObject::Fence(other_fence), Some(sig_other), [other.get(), 12, 0]);
    let snapshot = journal.snapshot();
    let t = DirectTimeline::read(&snapshot);
    assert_eq!(t.linked_batches(sig), [first, second]);
    assert_eq!(t.linked_batches(sig_other), [different]);
    assert_eq!(t.batches[&second].queue, Some(queue));
    assert_eq!(t.batches[&different].queue, Some(other));
    assert!(snapshot.threads[0].events.iter().all(|e| DirectKind::decode(e.kind) != Some(DirectKind::Completion)));
}

#[test]
fn wait_outcomes_and_fence_high_watermark_keep_original_observations() {
    let journal = Journal::new(1, 32).unwrap();
    let mut p = journal.register_current(None).unwrap();
    let fence = EventObject::Fence(FenceId::allocate().unwrap());
    let high = AtomicU64::new(0);
    let mut wait_ends = Vec::new();
    for (target, outcome, detail) in [(4, WaitOutcome::Reached, 0), (7, WaitOutcome::Timeout, 258),
        (9, WaitOutcome::Failed, u64::from(u32::MAX)), (10, WaitOutcome::Removed, 0)] {
        let begin = issue(&mut p, DirectKind::WaitBegin, fence, None, [target, 0, 0]);
        let end = issue(&mut p, DirectKind::WaitEnd, fence, Some(begin), [target, outcome as u64, detail]);
        wait_ends.push((begin, end, [target, outcome as u64, detail]));
    }
    for (value, expected) in [(4, 0), (8, 0), (u64::MAX, 2), (7, 1), (9, 0)] {
        let flags = observe_watermark(&high, value);
        assert_eq!(flags, expected);
        issue(&mut p, DirectKind::Completion, fence, None, [value, flags, Observation::FencePoll as u64]);
    }
    assert_eq!(high.load(Ordering::Relaxed), 9);
    let snapshot = journal.snapshot();
    let row = &snapshot.threads[0];
    for (begin, end, payload) in wait_ends {
        let i = row.events.iter().position(|e| e.id() == end).unwrap();
        assert_eq!(row.events[i].related, Some(begin));
        assert_eq!(row.payload(i), Some(payload));
    }
    assert_eq!(row.events.iter().filter(|e| DirectKind::decode(e.kind) == Some(DirectKind::Completion)).count(), 5);
}

#[test]
fn acceptance_and_later_watermark_are_reported_separately_per_fence() {
    let journal = Journal::new(1, 16).unwrap();
    let mut p = journal.register_current(None).unwrap();
    let queue = QueueId::allocate().unwrap();
    let id = FenceId::allocate().unwrap();
    let fence = EventObject::Fence(id);
    let failed = issue(&mut p, DirectKind::SignalBegin, fence, None, [queue.get(), 6, 0]);
    issue(&mut p, DirectKind::SignalEnd, fence, Some(failed), [queue.get(), 6, 0x80004005]);
    let request = issue(&mut p, DirectKind::SignalBegin, fence, None, [queue.get(), 7, 0]);
    let returned = issue(&mut p, DirectKind::SignalEnd, fence, Some(request), [queue.get(), 7, 0]);
    issue(&mut p, DirectKind::Completion, EventObject::Fence(FenceId::allocate().unwrap()), None, [9, 0, 3]);
    let initial = journal.snapshot();
    let t = DirectTimeline::read(&initial);
    assert_eq!(t.signal_evidence(failed), SignalEvidence::Failed { status: 0x80004005 });
    assert_eq!(t.signal_evidence(request), SignalEvidence::Accepted { fence: id, target: 7 });
    let signal_end = t.records(DirectKind::SignalEnd).find(|(event, _)| event.id() == returned).unwrap().0;
    while super::super::Timestamp::now().ticks() <= signal_end.timestamp.ticks() {
        std::hint::spin_loop();
    }
    let sample = issue(&mut p, DirectKind::Completion, fence, None, [5, 0, 3]);
    issue(&mut p, DirectKind::Completion, fence, None, [u64::MAX, 2, 3]);
    let later = journal.snapshot();
    let timeline = DirectTimeline::read(&later);
    assert_eq!(timeline.signal_evidence(request), SignalEvidence::Accepted { fence: id, target: 7 });
    let fences = timeline.fences();
    let old_query = fences.value(id, 5).next().unwrap();
    assert_eq!(old_query.evidence, super::super::FenceEvidence::Legacy);
    assert_eq!(old_query.end.unwrap().id(), sample);
}

#[test]
fn missing_boundary_or_unknown_member_is_never_a_complete_batch() {
    let journal = Journal::new(1, 4).unwrap();
    let mut p = journal.register_current(None).unwrap();
    let id = ExecuteBatchId::allocate().unwrap();
    let queue = EventObject::Queue(QueueId::allocate().unwrap());
    p.direct(DirectKind::ExecuteMember, None, None, [id.get(), 0, 0]).unwrap();
    let begin = issue(&mut p, DirectKind::ExecuteBegin, queue, None, [id.get(), 2, 1]);
    issue(&mut p, DirectKind::ExecuteReturn, queue, Some(begin), [id.get(), 0, 0]);
    let id2 = ExecuteBatchId::allocate().unwrap();
    let begin2 = issue(&mut p, DirectKind::ExecuteBegin, queue, None, [id2.get(), 0, 1]);
    assert_eq!(p.direct(DirectKind::ExecuteReturn, Some(queue), Some(begin2), [id2.get(), 0, 0]), Err(PublishError::Full));
    journal.note_unregistered();
    journal.freeze();
    let snapshot = JournalSnapshot::from_bytes(&journal.snapshot().to_bytes()).unwrap();
    assert_eq!(snapshot.unregistered_events, 1);
    assert_eq!(snapshot.threads[0].dropped_full, 1);
    assert!(snapshot.frozen);
    let t = DirectTimeline::read(&snapshot);
    assert!(!t.batches[&id].complete());
    assert!(!t.batches[&id2].complete());
    assert!(t.structured_text().contains("completeness=Unknown"));
}

#[test]
fn cross_thread_id_and_time_proximity_do_not_create_signal_links() {
    let journal = Journal::new(2, 16).unwrap();
    let queue = QueueId::allocate().unwrap();
    let list = CommandListIdentity::allocate().unwrap().recording();
    let (batch, returned, first) = {
        let mut p = journal.register_current(Some(100)).unwrap();
        let (batch, returned) = api_batch(&mut p, queue, &[list], None);
        (batch, returned, p.thread().id)
    };
    let (signal, second) = thread::scope(|scope| scope.spawn(|| {
        let mut p = journal.register_current(Some(100)).unwrap();
        let signal = issue(&mut p, DirectKind::SignalBegin, EventObject::Fence(FenceId::allocate().unwrap()),
            Some(returned), [queue.get(), 1, batch.get()]);
        (signal, p.thread().id)
    }).join().unwrap());
    assert_ne!(first, second);
    let drained = journal.drain();
    let t = DirectTimeline::read(&drained);
    assert!(t.batches[&batch].complete());
    assert!(t.linked_batches(signal).is_empty());
    assert!(drained.threads.iter().all(|row| row.exited));
    assert!(journal.snapshot().threads.is_empty());
    let fifo = &drained.threads[0].events;
    assert!(fifo.windows(2).all(|pair| pair[0].id() < pair[1].id()
        && pair[0].timestamp.ticks() <= pair[1].timestamp.ticks()));
}

#[test]
fn v2_sidecar_round_trips_with_original_envelopes() {
    let j = Journal::new(1, 2).unwrap();
    let mut p = j.register_current(None).unwrap();
    let queue = EventObject::Queue(QueueId::allocate().unwrap());
    issue(&mut p, DirectKind::QueueCreated, queue, None, [0; 3]);
    let v1 = j.snapshot().to_bytes();
    assert_eq!(&v1[8..10], &[1, 0]);
    assert_eq!(JournalSnapshot::from_bytes(&v1).unwrap(), j.snapshot());
    issue(&mut p, DirectKind::DeviceRemoved, queue, None, [0x887a0006, 0, 0]);
    let v2 = j.snapshot().to_bytes();
    assert_eq!(&v2[8..10], &[2, 0]);
    let reread = JournalSnapshot::from_bytes(&v2).unwrap();
    assert_eq!(reread, j.snapshot());
    assert!(JournalSnapshot::from_bytes(&v2[..v2.len() - 1]).is_err());
}

#[test]
fn concurrent_direct_publish_stays_bounded_and_keeps_each_chain() {
    let journal = Journal::new(4, 256).unwrap();
    thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                let mut p = journal.register_current(None).unwrap();
                let queue = QueueId::allocate().unwrap();
                let list = CommandListIdentity::allocate().unwrap().recording();
                let mut prior = None;
                for _ in 0..64 {
                    prior = Some(api_batch(&mut p, queue, &[list], prior).1);
                }
            });
        }
    });
    journal.freeze();
    let snap = journal.snapshot();
    let timeline = DirectTimeline::read(&snap);
    assert_eq!(timeline.batches.len(), 256);
    assert!(timeline.batches.values().all(Batch::complete));
    assert_eq!(snap.threads.iter().map(|r| r.events.len()).sum::<usize>(), 768);
    assert!(snap.threads.iter().all(|r| r.dropped_full == 0));
}

#[test]
#[ignore = "CPU throughput measurement"]
fn bounded_direct_cpu_throughput() {
    use std::hint::black_box;
    use std::time::Instant;
    const N: usize = 4096;
    const WAVES: usize = 24;
    let mut no_events = 0;
    let start = Instant::now();
    for i in 0..(WAVES * N * 4) {
        no_events += usize::from(black_box(i) == usize::MAX);
    }
    assert_eq!(no_events, 0);
    println!("no publisher baseline, {:.2} ns/iteration", start.elapsed().as_nanos() as f64 / (WAVES * N * 4) as f64);
    let idle = Journal::new(1, N as u32).unwrap();
    let start = Instant::now();
    for _ in 0..WAVES {
        black_box(idle.snapshot());
    }
    println!("enabled without producers or freeze, {:.0} ns/empty snapshot", start.elapsed().as_nanos() as f64 / WAVES as f64);
    for publishers in [1, 4] {
        let journal = Journal::new(publishers as u32, N as u32).unwrap();
        let queue = EventObject::Queue(QueueId::allocate().unwrap());
        let elapsed: u128 = (0..WAVES).map(|_| {
            let start = Instant::now();
            thread::scope(|s| {
                for _ in 0..publishers {
                    s.spawn(|| {
                        let mut p = journal.register_current(None).unwrap();
                        for i in 0..N {
                            black_box(issue(&mut p, DirectKind::ExecuteBegin, queue, None, [i as u64, 3, 1]));
                        }
                    });
                }
            });
            let measured = start.elapsed().as_nanos();
            assert_eq!(journal.drain().threads.iter().map(|row| row.events.len()).sum::<usize>(), N * publishers);
            measured
        }).sum();
        println!("{publishers} publishers, {} events, {:.1} aggregate ns/event (thread startup included, drain excluded)",
            WAVES * N * publishers, elapsed as f64 / (WAVES * N * publishers) as f64);
    }
}

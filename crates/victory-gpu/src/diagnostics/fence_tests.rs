use super::*;
use super::super::{EventKind, Journal, Producer};

fn emit(p: &mut Producer, kind: DirectKind, fence: FenceId, related: Option<EventId>, words: [u64; 3]) -> EventId {
    p.direct(kind, Some(EventObject::Fence(fence)), related, words).unwrap()
}

fn signal(p: &mut Producer, fence: FenceId, queue: QueueId, value: u64, hr: u64) -> (EventId, EventId) {
    let b = emit(p, DirectKind::SignalBegin, fence, None, [queue.get(), value, 0]);
    let e = emit(p, DirectKind::SignalEnd, fence, Some(b), [queue.get(), value, hr]);
    (b, e)
}

fn query(p: &mut Producer, fence: FenceId, linked_wait: Option<EventId>, value: u64) -> EventId {
    let source = if linked_wait.is_some() { Observation::AfterWait } else { Observation::FencePoll } as u64;
    let begin = emit(p, DirectKind::CompletionQuery, fence, linked_wait, [source, 0, 0]);
    emit(p, DirectKind::CompletionResult, fence, Some(begin), [value, u64::from(value == u64::MAX) * 2, source])
}

fn cpu_wait(
    p: &mut Producer, fence: FenceId, value: u64, receipt: Option<EventId>,
    result: WaitOutcome, detail: u64, observed: Option<u64>,
) -> (EventId, Option<EventId>) {
    let b = emit(p, DirectKind::WaitBegin, fence, receipt, [value, WAIT_WITH_RECEIPT, 0]);
    let sample = observed.map(|value| query(p, fence, Some(b), value));
    emit(p, DirectKind::WaitEnd, fence, Some(b), [value, result as u64, detail]);
    (b, sample)
}

fn queue_wait(p: &mut Producer, fence: FenceId, queue: QueueId, value: u64, receipt: Option<EventId>, hr: u64) -> EventId {
    let b = emit(p, DirectKind::QueueWaitBegin, fence, receipt, [queue.get(), value, QueueWaitSource::Upload as u64]);
    emit(p, DirectKind::QueueWaitEnd, fence, Some(b), [queue.get(), value, hr]);
    b
}

fn operation(t: &FenceTimeline, begin: EventId) -> &FenceOperation {
    t.operations.iter().find(|op| op.begin.is_some_and(|e| e.id() == begin)).unwrap()
}

#[test]
fn signal_preserves_repeated_rewound_and_failed_values_on_distinct_fences() {
    let j = Journal::new(1, 32).unwrap();
    let mut p = j.register_current(None).unwrap();
    let fence = FenceId::allocate().unwrap();
    let other = FenceId::allocate().unwrap();
    let queue = QueueId::allocate().unwrap();
    let q2 = QueueId::allocate().unwrap();
    let first = signal(&mut p, fence, queue, 20, 0).0;
    let repeat = signal(&mut p, fence, q2, 20, 0).0;
    let rewind = signal(&mut p, fence, queue, 6, 0).0;
    let fail = signal(&mut p, fence, q2, 21, 0x887a0005).0;
    signal(&mut p, other, queue, 20, 0);
    let snapshot = j.snapshot();
    let t = FenceTimeline::read(&snapshot);
    assert_eq!(t.value(fence, 20).count(), 2);
    assert_eq!(t.value(other, 20).count(), 1);
    assert_eq!(operation(&t, first).cpu_order(operation(&t, repeat)), Some(Ordering::Less));
    assert_eq!(operation(&t, repeat).queue, Some(q2));
    assert_eq!(operation(&t, rewind).target, Some(6));
    assert_eq!(operation(&t, fail).result, FenceResult::ApiFailed { hresult: 0x887a0005 });
}

#[test]
fn cpu_wait_result_is_separate_from_linked_numeric_completion() {
    let j = Journal::new(1, 64).unwrap();
    let mut p = j.register_current(None).unwrap();
    let f = FenceId::allocate().unwrap();
    let q = QueueId::allocate().unwrap();
    let (s, receipt) = signal(&mut p, f, q, 10, 0);
    let (below, sample) = cpu_wait(&mut p, f, 10, Some(receipt), WaitOutcome::Short, 0, Some(9));
    let (at_least, exact) = cpu_wait(&mut p, f, 10, Some(receipt), WaitOutcome::Reached, 0, Some(12));
    let (timeout, _) = cpu_wait(&mut p, f, 10, None, WaitOutcome::Timeout, 258, None);
    let (failed, _) = cpu_wait(&mut p, f, 10, Some(receipt), WaitOutcome::Failed, 0x80004005, None);
    let (event_only, _) = cpu_wait(&mut p, f, 10, None, WaitOutcome::EventSignalled, 0, None);
    let (removed, removed_sample) = cpu_wait(&mut p, f, 10, Some(receipt), WaitOutcome::Removed, 0, Some(u64::MAX));
    let (missing, _) = cpu_wait(&mut p, f, 10, Some(receipt), WaitOutcome::Reached, 0, None);
    let t = FenceTimeline::read(&j.snapshot());
    assert_eq!(operation(&t, below).signal, SignalDependency::Explicit { begin: s, end: receipt });
    assert_eq!(operation(&t, below).observation, WaitObservation::Below { value: 9, query: sample.unwrap() });
    assert_eq!(operation(&t, at_least).observation, WaitObservation::AtLeast { value: 12, query: exact.unwrap() });
    assert_eq!(operation(&t, timeout).result, FenceResult::CpuWait { outcome: WaitOutcome::Timeout, detail: 258 });
    assert_eq!(operation(&t, failed).result, FenceResult::CpuWait { outcome: WaitOutcome::Failed, detail: 0x80004005 });
    assert_eq!(operation(&t, failed).signal, SignalDependency::Unknown);
    assert_eq!(operation(&t, event_only).observation, WaitObservation::NotObserved);
    assert_eq!(operation(&t, removed).observation, WaitObservation::DeviceRemoved { query: removed_sample.unwrap() });
    assert_eq!(operation(&t, s).result, FenceResult::SignalAccepted);
    assert_eq!(operation(&t, missing).observation, WaitObservation::Unknown);
    assert_eq!(operation(&t, timeout).observation, WaitObservation::NotObserved);
}

#[test]
fn direct_queue_wait_needs_a_matching_successful_receipt_even_with_one_or_more_candidates() {
    let j = Journal::new(1, 64).unwrap();
    let mut p = j.register_current(None).unwrap();
    let f = FenceId::allocate().unwrap();
    let off = FenceId::allocate().unwrap();
    let a = QueueId::allocate().unwrap();
    let b = QueueId::allocate().unwrap();
    let (start, end) = signal(&mut p, f, a, 5, 0);
    let single = queue_wait(&mut p, f, a, 5, None, 0);
    signal(&mut p, f, b, 5, 0);
    let multiple = queue_wait(&mut p, f, b, 5, None, 0);
    let known = queue_wait(&mut p, f, b, 5, Some(end), 0);
    let wrong_fence = queue_wait(&mut p, off, b, 5, Some(end), 0);
    let wrong_value = queue_wait(&mut p, f, b, 6, Some(end), 0);
    let failed = queue_wait(&mut p, f, b, 5, Some(end), 0x80004005);
    let missing = queue_wait(&mut p, f, a, 100, None, 0);
    let t = FenceTimeline::read(&j.snapshot());
    for unknown in [single, multiple, wrong_fence, wrong_value, failed, missing] {
        assert_eq!(operation(&t, unknown).signal, SignalDependency::Unknown);
    }
    let op = operation(&t, known);
    assert_eq!(op.signal, SignalDependency::Explicit { begin: start, end });
    assert_eq!(op.queue, Some(b));
    assert_eq!(op.result, FenceResult::QueueWaitAccepted);
    assert_eq!(op.observation, WaitObservation::NotObserved);
    assert_eq!(operation(&t, failed).result, FenceResult::ApiFailed { hresult: 0x80004005 });
}

#[test]
fn delayed_completion_and_concurrent_queue_and_cpu_waits_do_not_infer_order() {
    use std::sync::Barrier;
    let j = Journal::new(3, 32).unwrap();
    let f = FenceId::allocate().unwrap();
    let q1 = QueueId::allocate().unwrap();
    let q2 = QueueId::allocate().unwrap();
    let queried = Barrier::new(2);
    let signalled = Barrier::new(2);
    let r = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut p = j.register_current(None).unwrap();
            let q = emit(&mut p, DirectKind::CompletionQuery, f, None, [Observation::FencePoll as u64, 0, 0]);
            let w = emit(&mut p, DirectKind::WaitBegin, f, None, [9, WAIT_WITH_RECEIPT, 0]);
            let raw = 11;
            // The observed value is from before the other signal's API.
            queried.wait();
            signalled.wait();
            emit(&mut p, DirectKind::CompletionResult, f, Some(q), [raw, 0, Observation::FencePoll as u64]);
            emit(&mut p, DirectKind::WaitEnd, f, Some(w), [9, WaitOutcome::EventSignalled as u64, 0]);
            let another_signal = signal(&mut p, f, q2, 9, 0).0;
            (w, q, another_signal)
        });
        let writer = scope.spawn(|| {
            let mut p = j.register_current(None).unwrap();
            let wait = emit(&mut p, DirectKind::QueueWaitBegin, f, None, [q2.get(), 9, 4]);
            queried.wait();
            let accepted = signal(&mut p, f, q1, 9, 0).0;
            signalled.wait();
            emit(&mut p, DirectKind::QueueWaitEnd, f, Some(wait), [q2.get(), 9, 0]);
            let other_cpu_wait = cpu_wait(&mut p, f, 9, None, WaitOutcome::EventSignalled, 0, None).0;
            (wait, accepted, other_cpu_wait)
        });
        (reader.join().unwrap(), writer.join().unwrap())
    });
    let snapshot = j.snapshot();
    let timeline = super::super::DirectTimeline::read(&snapshot);
    assert_eq!(timeline.signal_evidence(r.1.1), super::super::SignalEvidence::Accepted { fence: f, target: 9 });
    let t = timeline.fences();
    let delayed = operation(&t, r.0.1);
    assert!(delayed.result == FenceResult::Value { value: 11, flags: 0, source: Observation::FencePoll as u64 });
    assert_eq!(delayed.cpu_order(operation(&t, r.1.1)), None);
    assert_eq!(operation(&t, r.0.2).cpu_order(operation(&t, r.1.1)), None);
    assert_eq!(operation(&t, r.0.0).cpu_order(operation(&t, r.1.2)), None);
    assert_eq!(operation(&t, r.0.0).signal, SignalDependency::Unknown);
    assert_eq!(operation(&t, r.1.0).signal, SignalDependency::Unknown);
    assert_eq!(operation(&t, r.0.0).observation, WaitObservation::NotObserved);
}

#[test]
fn rolled_and_legacy_snapshots_preserve_raw_evidence_without_fabricating_links() {
    let j = Journal::new_rolling(1, 8).unwrap();
    let mut p = j.register_current(None).unwrap();
    let f = FenceId::allocate().unwrap();
    let q = QueueId::allocate().unwrap();
    let (_, end) = signal(&mut p, f, q, 5, 0);
    for _ in 0..5 { emit(&mut p, DirectKind::FenceCreated, f, None, [0; 3]); }
    let w = queue_wait(&mut p, f, q, 5, Some(end), 0);
    let prior = emit(&mut p, DirectKind::WaitBegin, f, None, [5, 0, 0]);
    emit(&mut p, DirectKind::WaitEnd, f, Some(prior), [5, WaitOutcome::EventSignalled as u64, 0]);
    emit(&mut p, DirectKind::Completion, f, Some(prior), [9, 0, Observation::AfterWait as u64]);
    let unfinished = emit(&mut p, DirectKind::CompletionQuery, f, None, [Observation::FencePoll as u64, 0, 0]);
    let snap = j.drain();
    assert_eq!(&snap.to_bytes()[8..10], &[2, 0]);
    let decoded = JournalSnapshot::from_bytes(&snap.to_bytes()).unwrap();
    assert_eq!(decoded, snap);
    let t = FenceTimeline::read(&decoded);
    assert_eq!(operation(&t, w).signal, SignalDependency::Unknown);
    assert_eq!(operation(&t, prior).observation, WaitObservation::Legacy);
    assert_eq!(operation(&t, unfinished).result, FenceResult::MissingBoundary);
    assert_eq!(t.value(f, 9).next().unwrap().evidence, FenceEvidence::Legacy);
    // The original P0-B view uses only pre-P0-D kinds. Structural decoding
    // keeps the unfamiliar kinds intact, and that reader can ignore them.
    assert!(decoded.threads[0].events.iter().any(|e| e.kind.code() > 0x111));
    let legacy_events: Vec<_> = decoded.threads[0].events.iter().filter(|e| e.kind.code() <= 0x111).collect();
    assert_eq!(legacy_events.iter().filter(|e| e.kind == EventKind::from_code(0x10f).unwrap()).count(), 1);
}

#[test]
fn surviving_query_result_keeps_raw_value_when_its_begin_rolled_out() {
    let j = Journal::new_rolling(1, 2).unwrap();
    let mut p = j.register_current(None).unwrap();
    let f = FenceId::allocate().unwrap();
    let completed = query(&mut p, f, None, 19);
    emit(&mut p, DirectKind::FenceCreated, f, None, [0; 3]);
    j.freeze();
    let t = FenceTimeline::read(&j.drain());
    let op = t.value(f, 19).next().unwrap();
    assert_eq!(op.result, FenceResult::MissingBoundary);
    assert_eq!(op.evidence, FenceEvidence::Unknown);
    assert_eq!(op.end.unwrap().id(), completed);
    assert_eq!(op.observed_value(), Some(19));
}

#[test]
fn explicit_cross_thread_handoff_uses_receipt_identity() {
    let j = Journal::new(2, 16).unwrap();
    let f = FenceId::allocate().unwrap();
    let q1 = QueueId::allocate().unwrap();
    let q2 = QueueId::allocate().unwrap();
    let mut p = j.register_current(None).unwrap();
    let (begin, receipt) = signal(&mut p, f, q1, 1, 0);
    let wait = std::thread::scope(|s| s.spawn(|| {
        let mut p = j.register_current(None).unwrap();
        queue_wait(&mut p, f, q2, 1, Some(receipt), 0)
    }).join().unwrap());
    let t = FenceTimeline::read(&j.snapshot());
    assert_eq!(operation(&t, wait).signal, SignalDependency::Explicit { begin, end: receipt });
    assert_eq!(operation(&t, wait).cpu_order(operation(&t, begin)), None);
    assert_eq!(operation(&t, wait).observation, WaitObservation::NotObserved);
}

#[test]
#[ignore = "CPU throughput measurement"]
fn fence_benchmark() {
    use std::time::Instant;
    const OPERATIONS: usize = 1024;
    let (q, f) = (QueueId::allocate().unwrap(), FenceId::allocate().unwrap());
    for workers in [1, 4] {
        let j = Journal::new(workers, 8192).unwrap();
        let start = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    let mut p = j.register_current(None).unwrap();
                    for v in 1..=OPERATIONS as u64 {
                        let (_, end) = signal(&mut p, f, q, v, 0);
                        std::hint::black_box(cpu_wait(&mut p, f, v, Some(end), WaitOutcome::Reached, 0, Some(v)));
                    }
                });
            }
        });
        let cost = start.elapsed();
        let snap = j.drain();
        let start = Instant::now();
        let timeline = FenceTimeline::read(&snap);
        let cold = start.elapsed();
        assert_eq!(timeline.operations.len(), workers as usize * OPERATIONS * 3);
        println!("{workers} producer(s): {:.1} ns/event (aggregate), offline {:?} for {} operations",
            cost.as_nanos() as f64 / (workers as usize * OPERATIONS * 6) as f64, cold, timeline.operations.len());
    }
}

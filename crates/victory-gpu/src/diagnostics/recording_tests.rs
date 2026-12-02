use super::*;
use super::super::{CommandListIdentity, CommandListId, Journal};
use super::super::recording::{RecordingSample, RecordingState, observe_bound};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::thread;

fn event(p: &mut Producer, kind: DirectKind, object: EventObject, anchor: Option<EventId>, words: [u64; 3]) -> EventId {
    p.direct(kind, Some(object), anchor, words).unwrap()
}

struct List {
    id: CommandListId,
    state: RecordingState,
}

impl List {
    fn new(p: &mut Producer) -> Self {
        let recording = CommandListIdentity::allocate().unwrap().recording();
        let state = RecordingState::empty();
        state.initialize(5);
        event(p, DirectKind::CommandListCreated, EventObject::CommandList(recording), None, [0; 3]);
        Self { id: recording.id, state }
    }

    fn close(&self, p: &mut Producer, ok: bool) {
        let recording = self.observe().unwrap().recording;
        let change = self.state.begin().unwrap();
        let value = close_state(change.old, ok);
        let anchor = event(p, DirectKind::Closed, EventObject::CommandList(recording), None, [u64::from(!ok), 0, 0]);
        self.state.finish(change, value, Some(anchor));
    }

    fn reset(&self, p: &mut Producer, ok: bool) {
        let old = self.observe().unwrap().recording;
        let change = self.state.begin().unwrap();
        let first = event(p, DirectKind::ResetBegin, EventObject::CommandList(old), None, [0; 3]);
        let (value, advanced) = reset_state(change.old, ok);
        let current = CommandListRecording {
            id: self.id, generation: super::super::RecordingGeneration::from_raw(value >> 2).unwrap(),
        };
        let anchor = event(p, DirectKind::ResetEnd, EventObject::CommandList(current), Some(first), [u64::from(!ok), u64::from(advanced), 0]);
        if ok && !advanced {
            self.state.invalidate();
        } else {
            self.state.finish(change, value, Some(anchor).filter(|_| advanced));
        }
    }

    fn observe(&self) -> Option<RecordingSample> {
        self.state.observe(self.id)
    }
}

fn members(p: &mut Producer, kind: DirectKind, batch: ExecuteBatchId, samples: &[Option<RecordingSample>]) {
    for (i, sample) in samples.iter().enumerate() {
        p.direct(kind, sample.map(|s| EventObject::CommandList(s.recording)), sample.and_then(|s| s.lifecycle),
            [batch.get(), i as u64, sample.map_or(0, |s| s.state)]).unwrap();
    }
}

fn submit(
    p: &mut Producer, queue: QueueId, lists: &[&List], between: impl FnOnce(&mut Producer),
) -> ExecuteBatchId {
    let batch = ExecuteBatchId::allocate().unwrap();
    let begin_observations: Vec<_> = lists.iter().map(|list| list.observe()).collect();
    members(p, DirectKind::ExecuteMember, batch, &begin_observations);
    let begin = event(p, DirectKind::ExecuteBegin, EventObject::Queue(queue), None, [batch.get(), lists.len() as u64, 1]);
    between(p);
    event(p, DirectKind::ExecuteReturn, EventObject::Queue(queue), Some(begin), [batch.get(), VERIFIED_MEMBERS, 0]);
    let end_observations: Vec<_> = lists.iter().map(|list| list.observe()).collect();
    members(p, DirectKind::ExecuteMemberEnd, batch, &end_observations);
    batch
}

#[test]
fn exact_generations_repeated_submits_and_argument_order() {
    let j = Journal::new_rolling(1, 64).unwrap();
    let mut p = j.register_current(None).unwrap();
    let q = QueueId::allocate().unwrap();
    let a = List::new(&mut p);
    let b = List::new(&mut p);
    a.close(&mut p, true);
    let a_first = a.observe().unwrap().recording;
    let first = submit(&mut p, q, &[&a], |_| {});
    a.reset(&mut p, true);
    a.close(&mut p, true);
    b.close(&mut p, true);
    let a_second = a.observe().unwrap().recording;
    let b_first = b.observe().unwrap().recording;
    let second = submit(&mut p, q, &[&b, &a], |_| {});
    let repeat = submit(&mut p, q, &[&a], |_| {});
    a.reset(&mut p, false);
    assert_eq!(a.observe().unwrap().recording, a_second);
    a.reset(&mut p, true);
    a.close(&mut p, true);
    let a_third = a.observe().unwrap().recording;
    let third = submit(&mut p, q, &[&a], |_| {});

    let snap = JournalSnapshot::from_bytes(&j.drain().to_bytes()).unwrap();
    let t = DirectTimeline::read(&snap);
    assert!([first, second, repeat, third].iter().all(|id| t.batches[id].complete()));
    assert_eq!(a_first.id, a_third.id);
    assert_eq!(a_third.generation.get(), a_first.generation.get() + 2);
    assert_eq!(t.batches[&second].members.values().map(|m| m.recording.unwrap()).collect::<Vec<_>>(), [b_first, a_second]);
    let history = t.recording_history(a_second);
    assert_eq!(history.verified_submissions, [(second, 1), (repeat, 0)]);
    assert!(history.lifecycle.iter().any(|(event, words)| {
        DirectKind::decode(event.kind) == Some(DirectKind::ResetEnd) && words[0] != 0
    }));
    assert_eq!(t.batch_order(second, repeat), Some(std::cmp::Ordering::Less));
    assert!(j.drain().threads[0].events.is_empty());
}

#[test]
fn reset_or_close_racing_execute_is_unknown_even_if_reset_fails() {
    let j = Journal::new(2, 64).unwrap();
    let mut p = j.register_current(None).unwrap();
    let q = QueueId::allocate().unwrap();
    let list = List::new(&mut p);
    list.close(&mut p, true);
    let mutator = || thread::scope(|scope| scope.spawn(|| {
        let mut other = j.register_current(None).unwrap();
        list.reset(&mut other, false);
    }).join().unwrap());
    let stale = submit(&mut p, q, &[&list], |_| mutator());
    let failed_reset = submit(&mut p, q, &[&list], |_| {});
    list.close(&mut p, true);
    let valid = submit(&mut p, q, &[&list], |_| {});
    list.close(&mut p, false);
    let failed_close = submit(&mut p, q, &[&list], |_| {});
    let snap = j.snapshot();
    let t = DirectTimeline::read(&snap);
    for id in [stale, failed_reset, failed_close] {
        let member = t.batches[&id].members[&0];
        assert_eq!(member.evidence, MemberEvidence::Unknown);
        assert_eq!(member.recording, None);
        assert!(!t.batches[&id].complete());
    }
    assert!(t.batches[&valid].complete());
}

#[test]
fn cross_thread_submit_can_identify_generation_without_ordering_queues() {
    let j = Journal::new(3, 32).unwrap();
    let mut p = j.register_current(None).unwrap();
    let q = QueueId::allocate().unwrap();
    let list = List::new(&mut p);
    list.close(&mut p, true);
    let overlap = std::sync::Barrier::new(2);
    let batches = thread::scope(|s| {
        let submit_here = || {
            let mut p = j.register_current(None).unwrap();
            submit(&mut p, q, &[&list], |_| { overlap.wait(); })
        };
        let a = s.spawn(submit_here);
        let b = s.spawn(submit_here);
        (a.join().unwrap(), b.join().unwrap())
    });
    let snap = j.snapshot();
    let t = DirectTimeline::read(&snap);
    assert!(t.batches[&batches.0].complete() && t.batches[&batches.1].complete());
    assert_eq!(t.batch_order(batches.0, batches.1), None);
    assert_eq!(t.recording_history(list.observe().unwrap().recording).verified_submissions.len(), 2);
}

#[test]
fn address_reuse_gets_a_distinct_recording_and_overlapping_mutations_go_unknown() {
    let a = CommandListIdentity::allocate().unwrap().recording();
    let b = CommandListIdentity::allocate().unwrap().recording();
    let address = AtomicUsize::new(0x1000);
    let id = AtomicU64::new(a.id.get());
    let state = RecordingState::empty();
    state.initialize(5);
    assert_eq!(observe_bound(&state, &address, &id, 0x1000).unwrap().recording, a);
    let changing = state.begin().unwrap();
    assert!(observe_bound(&state, &address, &id, 0x1000).is_none());
    thread::scope(|s| s.spawn(|| assert!(state.begin().is_none())).join().unwrap());
    state.finish(changing, 6, None);
    assert!(observe_bound(&state, &address, &id, 0x1000).is_none());
    address.store(0, SeqCst);
    assert!(observe_bound(&state, &address, &id, 0x1000).is_none());
    // Rebind the synthetic registry slot, not a real COM pointer.
    id.store(b.id.get(), SeqCst);
    state.initialize(5);
    address.store(0x1000, SeqCst);
    assert_eq!(observe_bound(&state, &address, &id, 0x1000).unwrap().recording, b);
    assert_ne!(a.id, b.id);
}

#[test]
fn rolling_keeps_recent_execute_evidence_and_does_not_invent_evicted_members() {
    let j = Journal::new_rolling(1, 8).unwrap();
    let mut p = j.register_current(None).unwrap();
    let q = QueueId::allocate().unwrap();
    let list = List::new(&mut p);
    list.close(&mut p, true);
    let mut recent = None;
    for _ in 0..15 { recent = Some(submit(&mut p, q, &[&list], |_| {})); }
    assert!(j.rolling_stats().overwritten > 0);
    let snap = j.snapshot();
    let t = DirectTimeline::read(&snap);
    assert!(t.batches[&recent.unwrap()].complete());
    assert!(t.recording_history(list.observe().unwrap().recording).lifecycle.is_empty());
    assert_eq!(j.drain(), snap);

    let batch = ExecuteBatchId::allocate().unwrap();
    let sample = [list.observe()];
    members(&mut p, DirectKind::ExecuteMember, batch, &sample);
    let begin = event(&mut p, DirectKind::ExecuteBegin, EventObject::Queue(q), None, [batch.get(), 1, 1]);
    event(&mut p, DirectKind::ExecuteReturn, EventObject::Queue(q), Some(begin), [batch.get(), VERIFIED_MEMBERS, 0]);
    for _ in 0..6 { event(&mut p, DirectKind::QueueCreated, EventObject::Queue(q), None, [0; 3]); }
    j.freeze();
    assert!(p.direct(DirectKind::ExecuteMemberEnd, None, None, [batch.get(), 0, 0]).is_err());
    let incomplete = j.drain();
    let t = DirectTimeline::read(&incomplete);
    assert!(!t.batches[&batch].complete());
    assert!(j.drain().threads[0].events.is_empty());
}

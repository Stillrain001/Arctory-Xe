//! Offline Fence evidence. IDs pair API boundaries and explicit handoffs.
//! Values and timestamps alone never establish a dependency.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use super::{
    DiagnosticEvent, DirectKind, EventId, EventObject, ExecuteBatchId, FenceId,
    JournalSnapshot, Observation, QueueId, WaitOutcome,
};

pub(super) const WAIT_WITH_RECEIPT: u64 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u64)]
pub enum QueueWaitSource {
    Residency = 1,
    BesideFill = 2,
    DeferredFill = 3,
    Upload = 4,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FenceOperationKind { Signal, CpuWait, QueueWait, Query }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FenceEvidence { Confirmed, Legacy, Unknown }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FenceResult {
    MissingBoundary,
    InvalidBoundary,
    SignalAccepted,
    QueueWaitAccepted,
    ApiFailed { hresult: u64 },
    CpuWait { outcome: WaitOutcome, detail: u64 },
    Value { value: u64, flags: u64, source: u64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignalDependency {
    /// The program explicitly supplied this accepted Signal as the wait input.
    /// It does not identify the GPU operation that actually satisfied the wait.
    Explicit { begin: EventId, end: EventId },
    Legacy,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitObservation {
    AtLeast { value: u64, query: EventId },
    Below { value: u64, query: EventId },
    DeviceRemoved { query: EventId },
    /// This API result carries no numeric completion observation.
    NotObserved,
    Legacy,
    Unknown,
}

#[derive(Debug)]
pub struct FenceOperation {
    pub kind: FenceOperationKind,
    pub fence: Option<FenceId>,
    pub queue: Option<QueueId>,
    /// Exact requested value. Use the raw result for a completion query.
    pub target: Option<u64>,
    /// Signal's batch hint. DirectTimeline::linked_batches checks the chain.
    pub batch_hint: Option<ExecuteBatchId>,
    pub begin: Option<DiagnosticEvent>,
    pub end: Option<DiagnosticEvent>,
    /// Original payloads, including the surviving half of a rolled pair.
    pub begin_words: Option<[u64; 3]>,
    pub end_words: Option<[u64; 3]>,
    pub evidence: FenceEvidence,
    pub result: FenceResult,
    pub signal: SignalDependency,
    pub observation: WaitObservation,
    pub queue_wait_source: Option<u64>,
}

struct Boundary {
    event: DiagnosticEvent,
    words: [u64; 3],
    kind: FenceOperationKind,
}

fn fence(event: &DiagnosticEvent) -> Option<FenceId> {
    match event.object { Some(EventObject::Fence(fence)) => Some(fence), _ => None }
}

fn wait_outcome(raw: u64) -> Option<WaitOutcome> {
    use WaitOutcome::*;
    match raw {
        1 => Some(Reached), 2 => Some(Timeout), 3 => Some(Failed),
        4 => Some(Removed), 5 => Some(Short), 6 => Some(EventSignalled),
        _ => None,
    }
}

fn cpu_pair(before: &DiagnosticEvent, after: &DiagnosticEvent) -> bool {
    after.related == Some(before.id()) && before.thread == after.thread && before.id() < after.id()
        && before.object == after.object
}

fn make_operation(kind: FenceOperationKind, begin: Option<Boundary>, end: Option<Boundary>, legacy: bool) -> FenceOperation {
    use FenceOperationKind::*;
    let raw = begin.as_ref().or(end.as_ref()).expect("at least one boundary");
    let queue = matches!(kind, Signal | QueueWait).then(|| QueueId::from_raw(raw.words[0])).flatten();
    let target = match kind {
        Signal | QueueWait => Some(raw.words[1]),
        CpuWait => Some(raw.words[0]),
        Query => None,
    };
    let old_wait = kind == CpuWait && begin.as_ref().is_some_and(|b| b.words[1] == 0);
    let mut op = FenceOperation {
        kind, fence: fence(&raw.event), queue, target,
        batch_hint: if kind == Signal { begin.as_ref().and_then(|b| ExecuteBatchId::from_raw(b.words[2])) } else { None },
        begin: begin.as_ref().map(|b| b.event), end: end.as_ref().map(|b| b.event),
        begin_words: begin.as_ref().map(|b| b.words), end_words: end.as_ref().map(|b| b.words),
        evidence: FenceEvidence::Unknown, result: FenceResult::MissingBoundary,
        signal: SignalDependency::Unknown, observation: WaitObservation::Unknown,
        queue_wait_source: if kind == QueueWait { begin.as_ref().map(|b| b.words[2]) } else { None },
    };
    if legacy {
        op.evidence = FenceEvidence::Legacy;
        op.result = FenceResult::Value { value: raw.words[0], flags: raw.words[1], source: raw.words[2] };
        return op;
    }
    let (Some(b), Some(e)) = (begin, end) else { return op };
    if !cpu_pair(&b.event, &e.event) || match kind {
        Signal | QueueWait => b.words[..2] != e.words[..2] || queue.is_none(),
        CpuWait => b.words[0] != e.words[0] || !matches!(b.words[1], 0 | WAIT_WITH_RECEIPT),
        Query => b.words[0] != e.words[2],
    } {
        op.result = FenceResult::InvalidBoundary;
        return op;
    }
    op.result = match kind {
        Signal | QueueWait if e.words[2] != 0 => FenceResult::ApiFailed { hresult: e.words[2] },
        Signal => FenceResult::SignalAccepted,
        QueueWait => FenceResult::QueueWaitAccepted,
        CpuWait => wait_outcome(e.words[1]).map_or(FenceResult::InvalidBoundary,
            |outcome| FenceResult::CpuWait { outcome, detail: e.words[2] }),
        Query => FenceResult::Value { value: e.words[0], flags: e.words[1], source: e.words[2] },
    };
    if kind == Signal && op.result == FenceResult::SignalAccepted {
        op.observation = WaitObservation::NotObserved;
    }
    if !matches!(op.result, FenceResult::InvalidBoundary) && op.fence.is_some() {
        op.evidence = if old_wait { FenceEvidence::Legacy } else { FenceEvidence::Confirmed };
        if old_wait {
            op.signal = SignalDependency::Legacy;
            op.observation = WaitObservation::Legacy;
        }
    }
    op
}

pub struct FenceTimeline {
    pub operations: Vec<FenceOperation>,
    by_fence: BTreeMap<FenceId, Vec<usize>>,
}

impl FenceTimeline {
    pub fn read(snapshot: &JournalSnapshot) -> Self {
        use DirectKind::*;
        use FenceOperationKind as K;
        let mut begins = BTreeMap::new();
        let mut ends = Vec::new();
        let mut ambiguous = BTreeSet::new();
        let mut operations = Vec::new();
        for row in &snapshot.threads {
            for (index, event) in row.events.iter().enumerate() {
                let words = row.payload(index).unwrap_or_default();
                let (kind, opens) = match DirectKind::decode(event.kind) {
                    Some(SignalBegin) => (K::Signal, true),
                    Some(SignalEnd) => (K::Signal, false),
                    Some(WaitBegin) => (K::CpuWait, true),
                    Some(WaitEnd) => (K::CpuWait, false),
                    Some(QueueWaitBegin) => (K::QueueWait, true),
                    Some(QueueWaitEnd) => (K::QueueWait, false),
                    Some(CompletionQuery) => (K::Query, true),
                    Some(CompletionResult) => (K::Query, false),
                    Some(Completion) => {
                        operations.push(make_operation(K::Query, None, Some(Boundary { event: *event, words, kind: K::Query }), true));
                        continue;
                    }
                    _ => continue,
                };
                let raw = Boundary { event: *event, words, kind };
                if opens {
                    if begins.insert(event.id(), raw).is_some() {
                        ambiguous.insert(event.id());
                    }
                } else {
                    ends.push(raw);
                }
            }
        }
        let mut end_keys = BTreeSet::new();
        for e in &ends {
            if let Some(id) = e.event.related && !end_keys.insert(id) {
                ambiguous.insert(id);
            }
        }
        for end in ends {
            let begin = end.event.related
                .filter(|id| !ambiguous.contains(id) && begins.get(id).is_some_and(|b| b.kind == end.kind))
                .and_then(|id| begins.remove(&id));
            operations.push(make_operation(end.kind, begin, Some(end), false));
        }
        for (_, begin) in begins {
            operations.push(make_operation(begin.kind, Some(begin), None, false));
        }

        // Accepted signals are indexed by the actual return EventId, not value.
        let mut signal_ends = BTreeMap::new();
        let mut queries = BTreeMap::<EventId, Vec<usize>>::new();
        for (index, op) in operations.iter().enumerate() {
            if op.evidence != FenceEvidence::Confirmed { continue; }
            if op.kind == K::Signal && op.result == FenceResult::SignalAccepted {
                if let Some(end) = op.end {
                    // Ambiguous return IDs cannot identify a receipt.
                    signal_ends.entry(end.id()).and_modify(|slot| *slot = None).or_insert(Some(index));
                }
            }
            if op.kind == K::Query && let Some(wait) = op.begin.and_then(|event| event.related) {
                queries.entry(wait).or_default().push(index);
            }
        }
        for index in 0..operations.len() {
            let op = &operations[index];
            if !matches!(op.kind, K::CpuWait | K::QueueWait) || op.evidence != FenceEvidence::Confirmed {
                continue;
            }
            let Some(begin) = op.begin else { continue };
            let accepted_wait = matches!(op.result,
                FenceResult::QueueWaitAccepted | FenceResult::CpuWait {
                    outcome: WaitOutcome::Reached | WaitOutcome::Short | WaitOutcome::Removed |
                        WaitOutcome::EventSignalled | WaitOutcome::Timeout, ..
                });
            let link = begin.related
                .and_then(|id| signal_ends.get(&id).copied().flatten())
                .map(|i| &operations[i])
                .and_then(|sig| {
                    let (start, end) = (sig.begin?, sig.end?);
                    (accepted_wait && sig.fence == op.fence && sig.target == op.target
                        && (end.thread != begin.thread || end.id() < begin.id()))
                        .then_some(SignalDependency::Explicit { begin: start.id(), end: end.id() })
                })
                .unwrap_or(SignalDependency::Unknown);
            let observation = if op.kind == K::CpuWait {
                queries.get(&begin.id()).and_then(|found| {
                    let mut matching = found.iter().filter_map(|&i| wait_observation(op, &operations[i]));
                    let result = matching.next()?;
                    matching.next().is_none().then_some(result)
                }).unwrap_or_else(|| {
                    // An event-only wait, timeout, or API failure does not
                    // assert that a subsequent numeric query was performed.
                    if !queries.contains_key(&begin.id()) && matches!(op.result, FenceResult::CpuWait {
                        outcome: WaitOutcome::EventSignalled | WaitOutcome::Timeout | WaitOutcome::Failed, ..
                    }) { WaitObservation::NotObserved }
                    else { WaitObservation::Unknown }
                })
            } else {
                // Queue Wait only enqueues the request.
                WaitObservation::NotObserved
            };
            operations[index].signal = link;
            operations[index].observation = observation;
        }

        let mut by_fence = BTreeMap::<FenceId, Vec<usize>>::new();
        for (index, op) in operations.iter().enumerate() {
            if let Some(fence) = op.fence { by_fence.entry(fence).or_default().push(index); }
        }
        Self { operations, by_fence }
    }

    /// Records for one fence. Iterator order is not a CPU or GPU ordering.
    pub fn history(&self, fence: FenceId) -> impl Iterator<Item = &FenceOperation> {
        self.by_fence.get(&fence).into_iter().flatten().map(|&i| &self.operations[i])
    }

    pub fn value(&self, fence: FenceId, value: u64) -> impl Iterator<Item = &FenceOperation> {
        self.history(fence).filter(move |op| op.target == Some(value)
            || op.observed_value() == Some(value))
    }
}

impl FenceOperation {
    /// A raw value may survive even if the begin marker rolled out.
    pub fn observed_value(&self) -> Option<u64> {
        (self.kind == FenceOperationKind::Query).then_some(self.end_words?[0])
    }

    /// Only compare complete, non-overlapping API boundaries on one CPU
    /// thread. This cannot establish execution order across GPU queues.
    pub fn cpu_order(&self, other: &Self) -> Option<Ordering> {
        let (start, end, next, last) = (self.begin?, self.end?, other.begin?, other.end?);
        if self.evidence == FenceEvidence::Unknown || other.evidence == FenceEvidence::Unknown || start.thread != next.thread {
            return None;
        }
        if end.id() < next.id() { Some(Ordering::Less) }
        else if last.id() < start.id() { Some(Ordering::Greater) }
        else { None }
    }
}

fn wait_observation(wait: &FenceOperation, query: &FenceOperation) -> Option<WaitObservation> {
    let (w, w_end, q, q_end) = (wait.begin?, wait.end?, query.begin?, query.end?);
    let FenceResult::Value { value, source, .. } = query.result else { return None };
    if query.fence != wait.fence || q.thread != w.thread || q.id() <= w.id() || q_end.id() >= w_end.id()
        || source != Observation::AfterWait as u64 {
        return None;
    }
    let (outcome, observation) = if value == u64::MAX {
        (WaitOutcome::Removed, WaitObservation::DeviceRemoved { query: q_end.id() })
    } else if value >= wait.target? {
        (WaitOutcome::Reached, WaitObservation::AtLeast { value, query: q_end.id() })
    } else {
        (WaitOutcome::Short, WaitObservation::Below { value, query: q_end.id() })
    };
    matches!(wait.result, FenceResult::CpuWait { outcome: result, .. } if result == outcome).then_some(observation)
}

#[cfg(test)]
#[path = "fence_tests.rs"]
mod tests;

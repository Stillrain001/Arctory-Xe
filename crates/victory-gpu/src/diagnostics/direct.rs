//! Fixed DIRECT records layered on the v1 event envelope. The three
//! sidecar words are committed in the same journal slot as the envelope.

use std::collections::BTreeMap;
use std::fmt::Write;

use super::{
    CommandListRecording, DiagnosticEvent, EventId, EventKind, EventObject, ExecuteBatchId,
    JournalSnapshot, Producer, PublishError, QueueId,
};

macro_rules! kinds {
    ($($name:ident = $value:literal),+ $(,)?) => {
        #[repr(u16)]
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum DirectKind { $($name = $value),+ }
        impl DirectKind {
            pub fn decode(event: EventKind) -> Option<Self> {
                match event.code() { $($value => Some(Self::$name),)+ _ => None }
            }
        }
    };
}

kinds! {
    QueueCreated = 0x100, QueueDestroyed = 0x101, FenceCreated = 0x102,
    CommandListCreated = 0x103, ResetBegin = 0x104, ResetEnd = 0x105,
    Closed = 0x106, CommandListReleased = 0x107,
    ExecuteBegin = 0x108, ExecuteMember = 0x109, ExecuteReturn = 0x10a,
    SignalBegin = 0x10b, SignalEnd = 0x10c,
    WaitBegin = 0x10d, WaitEnd = 0x10e, Completion = 0x10f,
    DeviceRemoved = 0x110, ExecuteMemberEnd = 0x111,
    QueueWaitBegin = 0x112, QueueWaitEnd = 0x113, CompletionQuery = 0x114, CompletionResult = 0x115,
}

/// Values for WaitEnd word 1. Word 2 carries the original HRESULT or Win32 status.
#[repr(u64)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitOutcome { Reached = 1, Timeout = 2, Failed = 3, Removed = 4, Short = 5, EventSignalled = 6 }

/// Completion word 2 identifies the existing API call site.
#[repr(u64)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Observation { AfterWait = 1, RelayPoll = 2, FencePoll = 3, SpanSlot = 4, Clock = 5, Probe = 6 }

/// Packed lifecycle state for the registered live list. The low two
/// bits describe Close, while the remaining bits hold the P0-A generation.
#[cfg(any(test, windows))]
pub(super) fn reset_state(previous: u64, succeeded: bool) -> (u64, bool) {
    if succeeded && previous >> 2 < u64::MAX >> 2 {
        (((previous >> 2) + 1) << 2 | 1, true)
    } else {
        (previous, false)
    }
}

#[cfg(any(test, windows))]
pub(super) fn close_state(previous: u64, succeeded: bool) -> u64 {
    previous & !3 | if succeeded { 2 } else { 3 }
}

#[cfg(any(test, windows))]
pub(super) fn observe_watermark(high: &std::sync::atomic::AtomicU64, completed: u64) -> u64 {
    if completed == u64::MAX { 2 }
    else { u64::from(completed < high.fetch_max(completed, std::sync::atomic::Ordering::Relaxed)) }
}

impl Producer {
    pub fn direct(
        &mut self, kind: DirectKind, object: Option<EventObject>, related: Option<EventId>, words: [u64; 3],
    ) -> Result<EventId, PublishError> {
        self.record_payload(EventKind::from_code(kind as u16).expect("nonzero direct kind"), object, related, words)
    }
}

pub(super) const VERIFIED_MEMBERS: u64 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemberEvidence {
    /// A P0-B snapshot observed the list only before Execute.
    Legacy,
    /// The same closed recording and lifecycle marker bracketed the call.
    Verified,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BatchMember {
    pub index: u64,
    pub recording: Option<CommandListRecording>,
    /// Status at submission: 0 unknown, 1 open, 2 closed, 3 close failed.
    pub state: u64,
    pub evidence: MemberEvidence,
}

#[derive(Debug)]
pub struct Batch {
    pub id: ExecuteBatchId,
    pub queue: Option<QueueId>,
    pub begin: Option<DiagnosticEvent>,
    pub returned: Option<DiagnosticEvent>,
    pub expected: Option<u64>,
    pub members: BTreeMap<u64, BatchMember>,
    malformed: bool,
}

impl Batch {
    /// Complete metadata means the API boundaries and every argument are
    /// identified. It says nothing about validation or GPU completion.
    pub fn complete(&self) -> bool {
        !self.malformed && self.queue.is_some() && self.begin.is_some() && self.returned.is_some()
            && self.expected == Some(self.members.len() as u64)
            && self.members.values().enumerate().all(|(i, m)| m.index == i as u64 && m.recording.is_some())
    }
}

/// CPU evidence for one signal request. Observation timestamps do not
/// name the GPU completion time. A sample applies to one FenceId only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignalEvidence {
    Unknown,
    Failed { status: u64 },
    Accepted { fence: super::FenceId, target: u64 },
    /// Retained for callers of the original API. Timestamp proximity no longer produces it.
    Observed { fence: super::FenceId, target: u64, completed: u64, event: EventId },
}

/// The records available in this snapshot for one generation. A rolling
/// snapshot can start after Create or Reset, and therefore omit that evidence.
#[derive(Debug, Default)]
pub struct RecordingHistory<'a> {
    pub lifecycle: Vec<(&'a DiagnosticEvent, [u64; 3])>,
    pub verified_submissions: Vec<(ExecuteBatchId, u64)>,
}

#[derive(Default)]
struct MemberObservations {
    before: BTreeMap<u64, DiagnosticEvent>,
    after: BTreeMap<u64, (DiagnosticEvent, u64)>,
    version: Option<u64>,
}

impl MemberObservations {
    fn reconcile(&self, batch: &mut Batch) {
        if self.version == Some(0) && self.after.is_empty() {
            return; // P0-B v2 snapshot with only the pre-Execute observation.
        }
        batch.malformed |= self.after.keys().any(|i| !batch.members.contains_key(i));
        for (index, member) in &mut batch.members {
            let stable = !batch.malformed && self.version == Some(VERIFIED_MEMBERS)
                && match (batch.begin, batch.returned, self.before.get(index), self.after.get(index)) {
                    (Some(begin), Some(returned), Some(before), Some((after, state))) =>
                        before.thread == begin.thread && returned.thread == begin.thread && after.thread == begin.thread
                        && before.id() < begin.id() && returned.id() < after.id()
                        && before.object == after.object && member.recording.is_some()
                        && before.related.is_some() && before.related == after.related
                        && member.state == 2 && *state == 2,
                    _ => false,
                };
            member.evidence = if stable { MemberEvidence::Verified } else { MemberEvidence::Unknown };
            if !stable {
                member.recording = None;
            }
        }
    }
}

pub struct DirectTimeline<'a> {
    pub snapshot: &'a JournalSnapshot,
    pub batches: BTreeMap<ExecuteBatchId, Batch>,
    signals: BTreeMap<EventId, (DiagnosticEvent, [u64; 3])>,
    returns: BTreeMap<EventId, ExecuteBatchId>,
    signal_ends: BTreeMap<EventId, (DiagnosticEvent, [u64; 3])>,
}

impl<'a> DirectTimeline<'a> {
    pub fn read(snapshot: &'a JournalSnapshot) -> Self {
        let mut batches = BTreeMap::new();
        let mut observations: BTreeMap<ExecuteBatchId, MemberObservations> = BTreeMap::new();
        let mut signals = BTreeMap::new();
        let mut returns = BTreeMap::new();
        let mut signal_ends = BTreeMap::new();
        for row in &snapshot.threads {
            for (i, event) in row.events.iter().enumerate() {
                let Some(kind) = DirectKind::decode(event.kind) else { continue };
                let payload = row.payload(i).unwrap_or_default();
                match kind {
                    DirectKind::SignalBegin => { signals.insert(event.id(), (*event, payload)); }
                    DirectKind::SignalEnd => {
                        if let Some(begin) = event.related {
                            signal_ends.insert(begin, (*event, payload));
                        }
                    }
                    _ => {}
                }
                if !matches!(kind, DirectKind::ExecuteBegin | DirectKind::ExecuteMember | DirectKind::ExecuteReturn | DirectKind::ExecuteMemberEnd) {
                    continue;
                }
                let [raw, value, flags] = payload;
                let Some(id) = ExecuteBatchId::from_raw(raw) else { continue };
                let batch = batches.entry(id).or_insert_with(|| Batch {
                    id, queue: None, begin: None, returned: None, expected: None, members: BTreeMap::new(), malformed: false,
                });
                let observed = observations.entry(id).or_default();
                match kind {
                    DirectKind::ExecuteMember => {
                        let recording = match event.object { Some(EventObject::CommandList(list)) => Some(list), _ => None };
                        batch.malformed |= batch.members.insert(value, BatchMember {
                            index: value, recording, state: flags, evidence: MemberEvidence::Legacy,
                        }).is_some();
                        observed.before.insert(value, *event);
                        continue;
                    }
                    DirectKind::ExecuteMemberEnd => {
                        batch.malformed |= observed.after.insert(value, (*event, flags)).is_some();
                        continue;
                    }
                    _ => {}
                }
                let queue = match event.object { Some(EventObject::Queue(queue)) => Some(queue), _ => None };
                batch.malformed |= queue.is_none() || (batch.queue.is_some() && batch.queue != queue);
                batch.queue = queue;
                if kind == DirectKind::ExecuteBegin {
                    batch.expected = Some(value);
                    batch.malformed |= batch.begin.replace(*event).is_some();
                } else {
                    batch.malformed |= batch.returned.replace(*event).is_some();
                    returns.insert(event.id(), id);
                    observed.version = Some(value);
                }
            }
        }
        for row in &snapshot.threads {
            for (i, event) in row.events.iter().enumerate() {
                if !matches!(DirectKind::decode(event.kind), Some(DirectKind::ExecuteMember | DirectKind::ExecuteReturn)) {
                    continue;
                }
                let [raw, _, _] = row.payload(i).unwrap_or_default();
                let Some(batch) = ExecuteBatchId::from_raw(raw).and_then(|id| batches.get_mut(&id)) else { continue };
                if let Some(begin) = batch.begin {
                    batch.malformed |= event.thread != begin.thread;
                    if DirectKind::decode(event.kind) == Some(DirectKind::ExecuteMember) {
                        batch.malformed |= event.id() >= begin.id();
                    } else {
                        batch.malformed |= event.related != Some(begin.id()) || event.id() <= begin.id();
                    }
                }
            }
        }
        for (id, observed) in observations {
            if let Some(batch) = batches.get_mut(&id) {
                observed.reconcile(batch);
            }
        }
        Self { snapshot, batches, signals, returns, signal_ends }
    }

    /// Return CPU API order only for non-overlapping boundaries on the same
    /// submitting thread and queue. Cross-thread and GPU execution order
    /// remain unknown here.
    pub fn batch_order(&self, a: ExecuteBatchId, b: ExecuteBatchId) -> Option<std::cmp::Ordering> {
        let (a, b) = (self.batches.get(&a)?, self.batches.get(&b)?);
        let (ab, ar, bb, br) = (a.begin?, a.returned?, b.begin?, b.returned?);
        if a.malformed || b.malformed || a.queue.is_none() || a.queue != b.queue || ab.thread != bb.thread {
            return None;
        }
        if ar.id() < bb.id() { Some(std::cmp::Ordering::Less) }
        else if br.id() < ab.id() { Some(std::cmp::Ordering::Greater) }
        else { None }
    }

    /// Recording candidates for a HostList's DRED debug name. Lifecycle
    /// sidecar word 2 stores the assigned number plus one; zero is absent
    /// (including legacy archives). Create, successful Reset and successful
    /// Close can each supply the alias. A name alone cannot identify which
    /// of several generations a DRED breadcrumb node describes.
    pub fn dred_recordings(&self, number: u32) -> Vec<CommandListRecording> {
        let encoded = u64::from(number) + 1;
        let mut found = BTreeMap::new();
        for (kind, check) in [
            (DirectKind::CommandListCreated, [None, Some(1)]),
            (DirectKind::ResetEnd, [Some(0), Some(1)]),
            (DirectKind::Closed, [Some(0), None]),
        ] {
            for (event, words) in self.records(kind) {
                if words[2] == encoded && check.iter().zip(words).all(|(expected, word)| expected.is_none_or(|n| n == word))
                    && let Some(EventObject::CommandList(recording)) = event.object
                {
                    found.insert((recording.id, recording.generation), recording);
                }
            }
        }
        found.into_values().collect()
    }

    /// Lists available lifecycle records and independently verified submits
    /// of an exact object/generation pair. Batch IDs identify calls, not order.
    pub fn recording_history(&self, recording: CommandListRecording) -> RecordingHistory<'_> {
        let mut history = RecordingHistory::default();
        for row in &self.snapshot.threads {
            for (i, event) in row.events.iter().enumerate() {
                if event.object == Some(EventObject::CommandList(recording))
                    && matches!(DirectKind::decode(event.kind),
                        Some(DirectKind::CommandListCreated | DirectKind::ResetBegin | DirectKind::ResetEnd |
                             DirectKind::Closed | DirectKind::CommandListReleased))
                {
                    history.lifecycle.push((event, row.payload(i).unwrap_or_default()));
                }
            }
        }
        for batch in self.batches.values() {
            history.verified_submissions.extend(batch.members.values().filter_map(|member| {
                (member.evidence == MemberEvidence::Verified && member.recording == Some(recording))
                    .then_some((batch.id, member.index))
            }));
        }
        history
    }

    /// Known batch-to-signal links. A signal can cover multiple calls; only
    /// explicit predecessor edges on the same CPU submission are followed.
    /// The returned vector need not account for concurrent queue calls.
    pub fn linked_batches(&self, signal: EventId) -> Vec<ExecuteBatchId> {
        let Some((event, [queue, _, last])) = self.signals.get(&signal).copied() else { return Vec::new() };
        let Some(mut batch) = ExecuteBatchId::from_raw(last).and_then(|id| self.batches.get(&id)) else { return Vec::new() };
        let mut previous = event.related;
        let mut before = event.id();
        let mut batches = Vec::new();
        loop {
            if batch.queue.map(QueueId::get) != Some(queue) { break; }
            let (Some(begin), Some(returned)) = (batch.begin, batch.returned) else { break };
            if begin.thread != event.thread || returned.thread != event.thread
                || previous != Some(returned.id()) || returned.related != Some(begin.id())
                || !(begin.id() < returned.id() && returned.id() < before) {
                break;
            }
            batches.push(batch.id);
            let Some(prior) = begin.related else { break };
            let Some(earlier) = self.returns.get(&prior).and_then(|id| self.batches.get(id)) else { break };
            previous = Some(prior);
            before = begin.id();
            batch = earlier;
        }
        batches.reverse();
        batches
    }

    /// Reports only the API result. Fence values, accepted wait inputs and
    /// scoped completion observations are available through fences().
    pub fn signal_evidence(&self, request: EventId) -> SignalEvidence {
        let Some(&(begin, [q1, v1, _])) = self.signals.get(&request) else { return SignalEvidence::Unknown };
        let Some(&(end, [q2, v2, status])) = self.signal_ends.get(&request) else { return SignalEvidence::Unknown };
        if begin.thread != end.thread || begin.id() >= end.id() || begin.object != end.object || q1 != q2 || v1 != v2 {
            return SignalEvidence::Unknown;
        }
        if status != 0 {
            return SignalEvidence::Failed { status };
        }
        let Some(EventObject::Fence(fence)) = end.object else { return SignalEvidence::Unknown };
        SignalEvidence::Accepted { fence, target: v1 }
    }

    pub fn fences(&self) -> super::FenceTimeline {
        super::FenceTimeline::read(self.snapshot)
    }

    pub fn records(&self, kind: DirectKind) -> impl Iterator<Item = (&DiagnosticEvent, [u64; 3])> {
        self.snapshot.threads.iter().flat_map(move |row| {
            row.events.iter().enumerate().filter_map(move |(i, event)| {
                (DirectKind::decode(event.kind) == Some(kind)).then(|| (event, row.payload(i).unwrap_or_default()))
            })
        })
    }

    /// Provides CPU observations and explicit links. Row order is per thread;
    /// batches are displayed by ID for lookup, with no inferred GPU order.
    pub fn structured_text(&self) -> String {
        let mut out = String::new();
        let mut drops = self.snapshot.reclaimed_full_drops;
        let mut incomplete = self.snapshot.reclaimed_incomplete;
        for row in &self.snapshot.threads {
            drops = drops.saturating_add(row.dropped_full);
            incomplete = incomplete.saturating_add(u64::from(row.incomplete_at_freeze));
            let _ = writeln!(out, "thread={} tid={:?} events={} full_drops={} interrupted={} exited={}",
                row.thread.id.get(), row.thread.os_tid, row.events.len(), row.dropped_full, row.incomplete_at_freeze, row.exited);
            for (i, e) in row.events.iter().enumerate() {
                let _ = writeln!(out, "  event={} ticks={} clock={:?}/{:?} kind={:?}/{} subject={:?} related={:?} words={:?}",
                    e.id().get(), e.timestamp.ticks(), e.timestamp.source(), e.timestamp.unit(), DirectKind::decode(e.kind), e.kind.code(),
                    e.object, e.related, row.payload(i));
                if DirectKind::decode(e.kind) == Some(DirectKind::SignalBegin) {
                    let batches = self.linked_batches(e.id());
                    let _ = writeln!(out, "    known_batch_links={batches:?}; signal_evidence={:?}; other queue work=Unknown",
                        self.signal_evidence(e.id()));
                }
            }
        }
        for b in self.batches.values() {
            let _ = writeln!(out, "batch={} queue={:?} expected={:?} completeness={} members={:?}",
                b.id.get(), b.queue, b.expected, if b.complete() { "complete" } else { "Unknown" }, b.members);
        }
        let _ = writeln!(out, "frozen={} full_drops={} interrupted={} rejected_registrations={} unregistered_events={}",
            self.snapshot.frozen, drops, incomplete, self.snapshot.rejected_registrations, self.snapshot.unregistered_events);
        out.push_str("scope=main DIRECT queue; auxiliary objects may be Unknown; COPY, external queues and Present internals excluded\n");
        out
    }
}

#[cfg(test)]
#[path = "direct_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "recording_tests.rs"]
mod recording_tests;

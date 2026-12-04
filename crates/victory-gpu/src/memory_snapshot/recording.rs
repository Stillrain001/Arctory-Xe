use super::{Holder, Ledger, ResourceId};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct RecordingId {
    pub list: u64,
    pub generation: u64,
}

impl RecordingId {
    pub(super) fn holder(self) -> Holder {
        Holder::Recording {
            list: self.list,
            generation: self.generation,
        }
    }

    fn of(holder: Holder) -> Option<Self> {
        match holder {
            Holder::Recording { list, generation } => Some(Self { list, generation }),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FencePoint {
    pub fence: u64,
    pub value: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordingEvent {
    Started(RecordingId),
    Closed(RecordingId),
    ReleaseStarted(RecordingId),
    Released(RecordingId),
    Submitted {
        submission: u64,
        recording: RecordingId,
        point: FencePoint,
    },
    FenceReached {
        submission: u64,
        point: FencePoint,
    },
    SubmissionFinished {
        submission: u64,
    },
    UnsupportedSubmission(RecordingId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordingPhase {
    Open,
    Closed,
    Releasing,
    Ended,
}

#[derive(Debug)]
pub struct RecordingEvidence {
    pub phase: RecordingPhase,
    pub resources: BTreeSet<ResourceId>,
    pub in_flight: usize,
}

#[derive(Debug)]
pub struct SubmissionEvidence {
    pub recording: RecordingId,
    pub point: FencePoint,
    pub submitted_ticks: u64,
    pub fence_reached_ticks: Option<u64>,
    pub finished_ticks: Option<u64>,
}

impl Ledger {
    pub(super) fn recording_hold_managed(&self, holder: Holder) -> bool {
        RecordingId::of(holder).is_some_and(|id| self.recordings.contains_key(&id))
    }

    pub(super) fn record_hold(&mut self, resource: ResourceId, holder: Holder) -> Option<()> {
        if matches!(holder, Holder::Submission(_)) {
            return None;
        }
        self.live_resource(resource)?;
        if let Some(id) = RecordingId::of(holder) {
            if let Some(recording) = self.recordings.get_mut(&id) {
                if recording.phase != RecordingPhase::Open {
                    return None;
                }
                recording.resources.insert(resource);
            } else if self.current_recordings.contains_key(&id.list) {
                return None;
            }
        }
        self.live_resource(resource)?.holds.insert(holder);
        Some(())
    }

    pub(super) fn logical_ended(&mut self, resource: ResourceId, ticks: u64) -> Option<()> {
        let logical = self.resources.get_mut(&resource)?;
        if logical.ended_ticks.is_some() || !logical.relations.is_empty() {
            return None;
        }
        // A last reference can run the wrapper destructor inside the real
        // copies.clear() / field drop, before the enclosing release returns.
        if logical.holds.iter().any(|&holder| {
            !RecordingId::of(holder)
                .and_then(|id| self.recordings.get(&id))
                .is_some_and(|recording| recording.phase == RecordingPhase::Releasing)
        }) {
            return None;
        }
        logical.holds.clear();
        logical.ended_ticks = Some(ticks);
        Some(())
    }

    pub(super) fn recording_event(&mut self, event: RecordingEvent, ticks: u64) -> Option<()> {
        match event {
            RecordingEvent::Started(id) => {
                if id.list == 0 || id.generation == 0 || self.recordings.contains_key(&id) {
                    return None;
                }
                if let Some(previous) = self.current_recordings.get(&id.list) {
                    if previous.generation >= id.generation
                        || self.recordings[previous].phase != RecordingPhase::Ended
                    {
                        return None;
                    }
                }
                self.current_recordings.insert(id.list, id);
                self.recordings.insert(
                    id,
                    RecordingEvidence {
                        phase: RecordingPhase::Open,
                        resources: BTreeSet::new(),
                        in_flight: 0,
                    },
                );
            }
            RecordingEvent::Closed(id) => {
                let recording = self.recordings.get_mut(&id)?;
                if recording.phase != RecordingPhase::Open || recording.resources.is_empty() {
                    return None;
                }
                recording.phase = RecordingPhase::Closed;
            }
            RecordingEvent::ReleaseStarted(id) => {
                let recording = self.recordings.get_mut(&id)?;
                if !matches!(
                    recording.phase,
                    RecordingPhase::Open | RecordingPhase::Closed
                ) || recording.in_flight != 0
                {
                    return None;
                }
                recording.phase = RecordingPhase::Releasing;
            }
            RecordingEvent::Released(id) => {
                let recording = self.recordings.get_mut(&id)?;
                if recording.phase != RecordingPhase::Releasing {
                    return None;
                }
                for resource in &recording.resources {
                    let logical = self.resources.get_mut(resource)?;
                    if logical.ended_ticks.is_none() && !logical.holds.remove(&id.holder()) {
                        return None;
                    }
                }
                recording.phase = RecordingPhase::Ended;
            }
            RecordingEvent::Submitted {
                submission,
                recording,
                point,
            } => {
                let observed = self.recordings.get_mut(&recording)?;
                if observed.phase != RecordingPhase::Closed
                    || self.submissions.contains_key(&submission)
                    || submission == 0
                    || point.fence == 0
                    || point.value == u64::MAX
                {
                    return None;
                }
                for resource in &observed.resources {
                    let logical = self.resources.get_mut(resource)?;
                    if logical.ended_ticks.is_some() || !logical.holds.contains(&recording.holder())
                    {
                        return None;
                    }
                    logical.holds.insert(Holder::Submission(submission));
                }
                observed.in_flight += 1;
                self.submissions.insert(
                    submission,
                    SubmissionEvidence {
                        recording,
                        point,
                        submitted_ticks: ticks,
                        fence_reached_ticks: None,
                        finished_ticks: None,
                    },
                );
            }
            RecordingEvent::FenceReached { submission, point } => {
                let observed = self.submissions.get_mut(&submission)?;
                if observed.point != point || observed.fence_reached_ticks.is_some() {
                    return None;
                }
                let recording = self.recordings.get_mut(&observed.recording)?;
                for resource in &recording.resources {
                    if !self
                        .resources
                        .get_mut(resource)?
                        .holds
                        .remove(&Holder::Submission(submission))
                    {
                        return None;
                    }
                }
                recording.in_flight = recording.in_flight.checked_sub(1)?;
                observed.fence_reached_ticks = Some(ticks);
            }
            RecordingEvent::SubmissionFinished { submission } => {
                let observed = self.submissions.get_mut(&submission)?;
                if observed.fence_reached_ticks.is_none() || observed.finished_ticks.is_some() {
                    return None;
                }
                observed.finished_ticks = Some(ticks);
            }
            RecordingEvent::UnsupportedSubmission(id) => {
                let recording = self.recordings.get(&id)?;
                for resource in &recording.resources {
                    self.uncertain_backings.extend(self.resources.get(resource)?.relations.values().copied());
                }
                self.unsupported_recordings.insert(id);
            }
        }
        Some(())
    }
}

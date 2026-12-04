//! Backing and logical-resource ledger. Only scalar observations are kept.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(any(test, all(windows, feature = "diagnostics")))]
use std::sync::{Mutex, atomic::{AtomicU64, Ordering}};

mod pooled;
pub use pooled::{HeapKind, Lease, LeaseId, LeasePhase, PoolEvent};
mod recording;
pub use recording::{
    FencePoint, RecordingEvent, RecordingEvidence, RecordingId, RecordingPhase, SubmissionEvidence,
};
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) mod runtime;
#[cfg(all(windows, feature = "diagnostics"))]
pub use runtime::{PENDING_LIMIT, begin_capture, capture_clock_ticks, drain_capture, identity, stop_capture};
#[cfg(all(windows, feature = "diagnostics"))]
mod metrics;
#[cfg(all(windows, feature = "diagnostics"))]
pub use metrics::{Metrics, ProcessMemory, Sample, SystemMemory, sample_metrics};
#[cfg(test)]
mod pooled_tests;
#[cfg(test)]
mod recording_tests;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct BackingId(pub u64);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ResourceId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Owner {
    HostTexture,
    LooseMirror,
    RegisteredMirror,
    TextureHeap,
    SharedHeap,
    UploadHeap,
    StagingHeap,
    Staging,
    Upload,
    Scratch,
    Send,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapacityKind {
    PrivateCommit,
    D3d12AllocationInfo,
    TextureHeap,
    SharedHeap,
    UploadHeap,
    StagingSpan,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Capacity {
    pub bytes: u64,
    pub kind: CapacityKind,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Side {
    Primary,
    CpuMirror,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Holder {
    Owner,
    Recording { list: u64, generation: u64 },
    Submission(u64),
    Opaque(u64),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Active,
    ListHeld,
    Retired,
    PoolIdle,
    Released,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    BackingCreated {
        id: BackingId,
        owner: Owner,
        all_holds_observed: bool,
    },
    CapacityConfirmed {
        id: BackingId,
        capacity: Capacity,
    },
    LogicalCreated {
        id: ResourceId,
        owner: Owner,
        logical_bytes: Option<u64>,
        wrapper_serial: u64,
    },
    Related {
        resource: ResourceId,
        side: Side,
        backing: BackingId,
    },
    Unresolved {
        resource: ResourceId,
        side: Side,
    },
    Unrelated {
        resource: ResourceId,
        side: Side,
        backing: BackingId,
    },
    HoldAdded {
        resource: ResourceId,
        holder: Holder,
    },
    HoldRemoved {
        resource: ResourceId,
        holder: Holder,
    },
    LogicalEnded {
        resource: ResourceId,
    },
    Retired {
        id: BackingId,
    },
    PoolReady {
        id: BackingId,
    },
    CheckedOut {
        id: BackingId,
    },
    EndUnobserved {
        id: BackingId,
    },
    BackingReleased {
        id: BackingId,
    },
    Recording(RecordingEvent),
    Pool(PoolEvent),
    LogicalIdle { resource: ResourceId, idle: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Record {
    pub sequence: u64,
    pub ticks: u64,
    pub thread: u64,
    pub event: Event,
}

#[derive(Debug, Clone)]
pub struct Identity {
    pub session_id: Option<String>,
    pub pid: u32,
    pub process_start_filetime: Option<u64>,
    pub qpc_frequency: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Journal {
    pub identity: Option<Identity>,
    pub records: Vec<Record>,
    pub lost_records: u64,
    pub published_through: u64,
    pub sealed: bool,
}

impl Journal {
    /// Declare the end of the capture after the producer is stopped.
    /// Unclosed lifetimes stay unknown, even if their last recorded state was active.
    pub fn seal(mut self) -> Self {
        self.sealed = true;
        self
    }
}

#[cfg(test)]
struct Log<const N: usize> {
    records: [Option<Record>; N],
    len: usize,
}

/// A bounded prefix for one session. The render path never waits for this lock.
/// A whole group is accepted or lost together.
#[cfg(test)]
pub(crate) struct Recorder<const N: usize> {
    log: Mutex<Log<N>>,
    lost: AtomicU64,
}

#[cfg(test)]
impl<const N: usize> Recorder<N> {
    pub(crate) const fn new() -> Self {
        Self {
            log: Mutex::new(Log {
                records: [None; N],
                len: 0,
            }),
            lost: AtomicU64::new(0),
        }
    }

    pub(crate) fn lose(&self, count: u64) {
        self.lost.fetch_add(count, Ordering::Relaxed);
    }

    pub(crate) fn record(&self, thread: u64, ticks: u64, events: &[Event]) -> bool {
        let Ok(mut log) = self.log.try_lock() else {
            self.lose(events.len() as u64);
            return false;
        };
        if events.len() > N - log.len {
            self.lose(events.len() as u64);
            return false;
        }
        for &event in events {
            let index = log.len;
            log.records[index] = Some(Record {
                sequence: index as u64 + 1,
                ticks,
                thread,
                event,
            });
            log.len += 1;
        }
        true
    }

    pub(crate) fn snapshot(&self) -> Journal {
        let log = self.log.lock().unwrap_or_else(|e| e.into_inner());
        Journal {
            identity: None,
            records: log.records[..log.len].iter().flatten().copied().collect(),
            lost_records: self.lost.load(Ordering::Relaxed),
            published_through: log.len as u64,
            sealed: false,
        }
    }
}

#[derive(Debug)]
pub struct LogicalResource {
    pub owner: Owner,
    pub logical_bytes: Option<u64>,
    pub wrapper_serial: u64,
    pub created_ticks: u64,
    pub ended_ticks: Option<u64>,
    pub relations: BTreeMap<Side, BackingId>,
    pub unresolved: BTreeSet<Side>,
    pub holds: BTreeSet<Holder>,
    pub idle: bool,
}

#[derive(Debug)]
pub struct Backing {
    pub owner: Owner,
    pub created_ticks: u64,
    pub capacity: Option<Capacity>,
    pub retired_ticks: Option<u64>,
    pub pool_ready_ticks: Option<u64>,
    pub released_ticks: Option<u64>,
    pub end_unobserved_ticks: Option<u64>,
    all_holds_observed: bool,
}

#[derive(Default, Debug)]
pub struct Ledger {
    pub backings: BTreeMap<BackingId, Backing>,
    pub resources: BTreeMap<ResourceId, LogicalResource>,
    pub lost_records: u64,
    pub sequence_errors: u64,
    pub transition_errors: u64,
    pub sealed: bool,
    pub recordings: BTreeMap<RecordingId, RecordingEvidence>,
    pub submissions: BTreeMap<u64, SubmissionEvidence>,
    pub unsupported_recordings: BTreeSet<RecordingId>,
    pub uncertain_backings: BTreeSet<BackingId>,
    pub heaps: BTreeMap<BackingId, HeapKind>,
    pub leases: BTreeMap<LeaseId, Lease>,
    pub lease_relations: BTreeMap<(ResourceId, Side), LeaseId>,
    occupied_ranges: BTreeMap<(BackingId, u64), LeaseId>,
    current_recordings: BTreeMap<u64, RecordingId>,
    related_resources: BTreeMap<BackingId, BTreeSet<ResourceId>>,
}

#[derive(Default, Debug, Eq, PartialEq)]
pub struct Totals {
    pub active: u128,
    pub list_held: u128,
    pub retired: u128,
    pub pool_idle: u128,
    pub unknown_known_capacity: u128,
}

#[derive(Default, Debug, Eq, PartialEq)]
pub struct OwnerTotals {
    pub private_commit: Totals,
    pub d3d12_layout: Totals,
    pub texture_heaps: Totals,
    pub shared_heaps: Totals,
    pub upload_heaps: Totals,
    pub staging_spans: Totals,
    pub unknown_capacity_count: usize,
    pub unresolved_logical_sides: usize,
}

impl Ledger {
    pub fn replay(journal: &Journal) -> Self {
        let mut ledger = Self {
            lost_records: journal.lost_records,
            sealed: journal.sealed,
            ..Self::default()
        };
        let mut by_sequence = BTreeMap::new();
        for record in &journal.records {
            match by_sequence.entry(record.sequence) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(record);
                }
                std::collections::btree_map::Entry::Occupied(entry) if *entry.get() == record => {}
                _ => {
                    ledger.sequence_errors += 1;
                }
            }
        }
        let mut previous = 0u64;
        for (&sequence, record) in &by_sequence {
            if sequence != previous.saturating_add(1) {
                ledger.sequence_errors += 1;
            }
            previous = sequence;
            if ledger.apply(record.event, record.ticks).is_none() {
                ledger.transition_errors += 1;
            }
        }
        if previous != journal.published_through {
            ledger.sequence_errors += 1;
        }
        ledger
    }

    fn prefix_corrupt(&self) -> bool {
        self.lost_records != 0 || self.sequence_errors != 0 || self.transition_errors != 0
    }

    pub fn tainted(&self) -> bool {
        self.prefix_corrupt() || !self.unsupported_recordings.is_empty()
    }

    pub fn state(&self, id: BackingId) -> State {
        let Some(backing) = self.backings.get(&id) else {
            return State::Unknown;
        };
        if self.prefix_corrupt() || self.uncertain_backings.contains(&id) || self.heaps.contains_key(&id) {
            return State::Unknown;
        }
        if backing.released_ticks.is_some() {
            return State::Released;
        }
        if self.sealed || backing.end_unobserved_ticks.is_some() {
            return State::Unknown;
        }
        let mut recording = false;
        let mut opaque = false;
        for resource in self.related_resources.get(&id).into_iter().flatten() {
            let logical = &self.resources[resource];
            if logical.holds.contains(&Holder::Owner) {
                return if logical.idle { State::PoolIdle } else { State::Active };
            }
            recording |= logical
                .holds
                .iter()
                .any(|h| matches!(h, Holder::Recording { .. } | Holder::Submission(_)));
            opaque |= logical.holds.iter().any(|h| matches!(h, Holder::Opaque(_)));
        }
        if backing.retired_ticks.is_some() {
            State::Retired
        } else if backing.pool_ready_ticks.is_some() {
            State::PoolIdle
        } else if recording && !opaque && backing.all_holds_observed {
            State::ListHeld
        } else {
            State::Unknown
        }
    }

    pub fn totals(&self, owner: Owner) -> OwnerTotals {
        let mut totals = OwnerTotals {
            unresolved_logical_sides: self
                .resources
                .values()
                .filter(|r| r.owner == owner)
                .map(|r| r.unresolved.len())
                .sum(),
            ..OwnerTotals::default()
        };
        for (&id, backing) in self.backings.iter().filter(|(_, b)| b.owner == owner) {
            let state = self.state(id);
            if state == State::Released {
                continue;
            }
            let Some(capacity) = backing.capacity else {
                totals.unknown_capacity_count += 1;
                continue;
            };
            let bytes = u128::from(capacity.bytes);
            let domain = match capacity.kind {
                CapacityKind::PrivateCommit => &mut totals.private_commit,
                CapacityKind::D3d12AllocationInfo => &mut totals.d3d12_layout,
                CapacityKind::TextureHeap => &mut totals.texture_heaps,
                CapacityKind::SharedHeap => &mut totals.shared_heaps,
                CapacityKind::UploadHeap => &mut totals.upload_heaps,
                CapacityKind::StagingSpan => &mut totals.staging_spans,
            };
            if self.heaps.contains_key(&id) {
                self.heap_totals(id, capacity.bytes, domain);
                continue;
            }
            match state {
                State::Active => domain.active += bytes,
                State::ListHeld => domain.list_held += bytes,
                State::Retired => domain.retired += bytes,
                State::PoolIdle => domain.pool_idle += bytes,
                State::Unknown => domain.unknown_known_capacity += bytes,
                State::Released => unreachable!(),
            }
        }
        totals
    }

    fn has_relation(&self, id: BackingId) -> bool {
        self.related_resources
            .get(&id)
            .is_some_and(|resources| !resources.is_empty())
    }

    fn live_resource(&mut self, id: ResourceId) -> Option<&mut LogicalResource> {
        let resource = self.resources.get_mut(&id)?;
        resource.ended_ticks.is_none().then_some(resource)
    }

    fn live_backing(&mut self, id: BackingId) -> Option<&mut Backing> {
        let backing = self.backings.get_mut(&id)?;
        backing.released_ticks.is_none().then_some(backing)
    }

    fn apply(&mut self, event: Event, ticks: u64) -> Option<()> {
        match event {
            Event::BackingCreated {
                id,
                owner,
                all_holds_observed,
            } => {
                let backing = self.backings.entry(id).or_insert(Backing {
                    owner,
                    created_ticks: ticks,
                    capacity: None,
                    retired_ticks: None,
                    pool_ready_ticks: None,
                    released_ticks: None,
                    end_unobserved_ticks: None,
                    all_holds_observed,
                });
                if backing.owner != owner
                    || backing.all_holds_observed != all_holds_observed
                    || backing.released_ticks.is_some()
                {
                    return None;
                }
            }
            Event::CapacityConfirmed { id, capacity } => {
                let backing = self.live_backing(id)?;
                if capacity.bytes == 0 || backing.capacity.is_some_and(|old| old != capacity) {
                    return None;
                }
                backing.capacity = Some(capacity);
            }
            Event::LogicalCreated {
                id,
                owner,
                logical_bytes,
                wrapper_serial,
            } => {
                let resource = self.resources.entry(id).or_insert(LogicalResource {
                    owner,
                    logical_bytes,
                    wrapper_serial,
                    created_ticks: ticks,
                    ended_ticks: None,
                    relations: BTreeMap::new(),
                    unresolved: BTreeSet::new(),
                    holds: BTreeSet::new(),
                    idle: false,
                });
                if resource.owner != owner
                    || resource.logical_bytes != logical_bytes
                    || resource.wrapper_serial != wrapper_serial
                    || resource.ended_ticks.is_some()
                {
                    return None;
                }
            }
            Event::Related {
                resource,
                side,
                backing,
            } => {
                if self.live_backing(backing)?.pool_ready_ticks.is_some() {
                    return None;
                }
                let logical = self.live_resource(resource)?;
                if logical
                    .relations
                    .get(&side)
                    .is_some_and(|&old| old != backing)
                {
                    return None;
                }
                logical.unresolved.remove(&side);
                logical.relations.insert(side, backing);
                self.related_resources
                    .entry(backing)
                    .or_default()
                    .insert(resource);
            }
            Event::Unresolved { resource, side } => {
                let logical = self.live_resource(resource)?;
                if logical.relations.contains_key(&side) {
                    return None;
                }
                logical.unresolved.insert(side);
            }
            Event::Unrelated {
                resource,
                side,
                backing,
            } => {
                let logical = self.live_resource(resource)?;
                if logical.relations.get(&side) != Some(&backing) {
                    return None;
                }
                logical.relations.remove(&side);
                let still_related = logical.relations.values().any(|&target| target == backing);
                if let Some(lease) = self.lease_relations.remove(&(resource, side)) {
                    self.leases.get_mut(&lease)?.resources.remove(&(resource, side));
                }
                if !still_related {
                    self.related_resources.get_mut(&backing)?.remove(&resource);
                }
            }
            Event::HoldAdded { resource, holder } => {
                self.record_hold(resource, holder)?;
            }
            Event::HoldRemoved { resource, holder } => {
                if matches!(holder, Holder::Submission(_)) || self.recording_hold_managed(holder) {
                    return None;
                }
                if !self.live_resource(resource)?.holds.remove(&holder) {
                    return None;
                }
            }
            Event::LogicalEnded { resource } => {
                self.logical_ended(resource, ticks)?;
            }
            Event::Retired { id } => {
                let backing = self.live_backing(id)?;
                if backing.pool_ready_ticks.is_some() {
                    return None;
                }
                backing.retired_ticks.get_or_insert(ticks);
            }
            Event::PoolReady { id } => {
                if self.has_relation(id) {
                    return None;
                }
                let backing = self.live_backing(id)?;
                backing.retired_ticks = None;
                backing.pool_ready_ticks.get_or_insert(ticks);
            }
            Event::CheckedOut { id } => {
                self.live_backing(id)?.pool_ready_ticks.take()?;
            }
            Event::EndUnobserved { id } => {
                self.live_backing(id)?
                    .end_unobserved_ticks
                    .get_or_insert(ticks);
            }
            Event::Recording(event) => self.recording_event(event, ticks)?,
            Event::Pool(event) => self.pool_event(event, ticks)?,
            Event::LogicalIdle { resource, idle } => self.live_resource(resource)?.idle = idle,
            Event::BackingReleased { id } => {
                if self.heaps.contains_key(&id) || self.has_relation(id) {
                    return None;
                }
                self.backings
                    .get_mut(&id)?
                    .released_ticks
                    .get_or_insert(ticks);
            }
        }
        Some(())
    }
}

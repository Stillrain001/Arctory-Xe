//! Allocator block spans and suballocation leases. A lease never owns the parent bytes.

use super::*;
use std::ops::Bound::{Excluded, Included};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct LeaseId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeapKind {
    Texture,
    Shared,
    Upload,
    Staging,
}

impl HeapKind {
    fn classification(self) -> (Owner, CapacityKind) {
        match self {
            Self::Texture => (Owner::TextureHeap, CapacityKind::TextureHeap),
            Self::Shared => (Owner::SharedHeap, CapacityKind::SharedHeap),
            Self::Upload => (Owner::UploadHeap, CapacityKind::UploadHeap),
            Self::Staging => (Owner::StagingHeap, CapacityKind::StagingSpan),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeasePhase {
    CheckedOut,
    Resting,
    Returned,
    Unknown,
}

#[derive(Debug)]
pub struct Lease {
    pub parent: BackingId,
    pub offset: u64,
    pub bytes: u64,
    pub phase: LeasePhase,
    pub created_ticks: u64,
    pub changed_ticks: u64,
    pub resources: BTreeSet<(ResourceId, Side)>,
    was_bound: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PoolEvent {
    HeapCreated { id: BackingId, kind: HeapKind, bytes: u64 },
    LeaseAcquired { id: LeaseId, parent: BackingId, offset: u64, bytes: u64 },
    Bound { lease: LeaseId, resource: ResourceId, side: Side },
    Unbound { lease: LeaseId, resource: ResourceId, side: Side },
    Resting(LeaseId),
    Returned(LeaseId),
    Unobserved(LeaseId),
    HeapDetached(BackingId),
}

impl Ledger {
    pub(super) fn pool_event(&mut self, event: PoolEvent, ticks: u64) -> Option<()> {
        match event {
            PoolEvent::HeapCreated { id, kind, bytes } => {
                if self.backings.contains_key(&id) || bytes == 0 {
                    return None;
                }
                let (owner, kind_of_bytes) = kind.classification();
                self.apply(Event::BackingCreated { id, owner, all_holds_observed: false }, ticks)?;
                self.apply(Event::CapacityConfirmed { id, capacity: Capacity { bytes, kind: kind_of_bytes } }, ticks)?;
                self.heaps.insert(id, kind);
            }
            PoolEvent::LeaseAcquired { id, parent, offset, bytes } => {
                let backing = self.backings.get(&parent)?;
                let end = offset.checked_add(bytes)?;
                if bytes == 0 || !self.heaps.contains_key(&parent) || backing.end_unobserved_ticks.is_some()
                    || end > backing.capacity?.bytes || self.leases.contains_key(&id)
                {
                    return None;
                }
                if self.occupied_ranges.range((Included((parent, 0)), Excluded((parent, end))))
                    .next_back().is_some_and(|(&(p, start), lease)| p == parent && start + self.leases[lease].bytes > offset)
                {
                    return None;
                }
                self.occupied_ranges.insert((parent, offset), id);
                self.leases.insert(id, Lease {
                    parent, offset, bytes, phase: LeasePhase::CheckedOut, created_ticks: ticks,
                    changed_ticks: ticks, resources: BTreeSet::new(), was_bound: false,
                });
            }
            PoolEvent::Bound { lease, resource, side } => {
                let allocation = self.leases.get(&lease)?;
                if allocation.phase != LeasePhase::CheckedOut || self.lease_relations.contains_key(&(resource, side)) {
                    return None;
                }
                let parent = allocation.parent;
                self.apply(Event::Related { resource, side, backing: parent }, ticks)?;
                self.lease_relations.insert((resource, side), lease);
                let allocation = self.leases.get_mut(&lease)?;
                allocation.resources.insert((resource, side));
                allocation.was_bound = true;
            }
            PoolEvent::Unbound { lease, resource, side } => {
                if self.lease_relations.get(&(resource, side)) != Some(&lease) { return None; }
                let backing = self.leases.get(&lease)?.parent;
                self.apply(Event::Unrelated { resource, side, backing }, ticks)?;
            }
            PoolEvent::Resting(id) | PoolEvent::Unobserved(id) => {
                let lease = self.leases.get_mut(&id)?;
                if lease.phase != LeasePhase::CheckedOut {
                    return None;
                }
                lease.phase = if matches!(event, PoolEvent::Resting(_)) { LeasePhase::Resting } else { LeasePhase::Unknown };
                lease.changed_ticks = ticks;
            }
            PoolEvent::Returned(id) => {
                let lease = self.leases.get_mut(&id)?;
                if lease.phase != LeasePhase::Resting || !lease.resources.is_empty() {
                    return None;
                }
                self.occupied_ranges.remove(&(lease.parent, lease.offset));
                lease.phase = LeasePhase::Returned;
                lease.changed_ticks = ticks;
            }
            PoolEvent::HeapDetached(id) => {
                if !self.heaps.contains_key(&id)
                    || self.occupied_ranges.range((id, 0)..=(id, u64::MAX)).next().is_some()
                {
                    return None;
                }
                self.apply(Event::EndUnobserved { id }, ticks)?;
            }
        }
        Some(())
    }

    pub fn lease_state(&self, id: LeaseId) -> State {
        let Some(lease) = self.leases.get(&id) else { return State::Unknown; };
        if self.prefix_corrupt() || self.sealed || self.uncertain_backings.contains(&lease.parent) {
            return State::Unknown;
        }
        match lease.phase {
            LeasePhase::Returned => State::PoolIdle,
            LeasePhase::Resting => State::Retired,
            LeasePhase::Unknown => State::Unknown,
            LeasePhase::CheckedOut => {
                if lease.resources.is_empty() {
                    // Once the wrapper is gone, only the allocator callback
                    // can disambiguate a native hold from allocator retirement.
                    return if lease.was_bound { State::Unknown } else { State::Active };
                }
                let mut idle = false;
                let mut recording = false;
                let mut opaque = false;
                for &(resource, _) in &lease.resources {
                    let logical = &self.resources[&resource];
                    if logical.holds.contains(&Holder::Owner) {
                        if !logical.idle {
                            return State::Active;
                        }
                        idle = true;
                    }
                    recording |= logical.holds.iter().any(|holder| matches!(holder,
                        Holder::Recording { .. } | Holder::Submission(_)));
                    opaque |= logical.holds.iter().any(|holder| matches!(holder, Holder::Opaque(_)));
                }
                if idle && lease.resources.iter().all(|&(resource, _)| {
                    let row = &self.resources[&resource];
                    row.idle && row.holds.iter().all(|holder| *holder == Holder::Owner)
                }) {
                    State::PoolIdle
                } else if opaque {
                    State::Unknown
                } else if recording {
                    State::ListHeld
                } else {
                    State::Retired
                }
            }
        }
    }

    pub(super) fn heap_totals(&self, id: BackingId, capacity: u64, totals: &mut Totals) {
        if self.prefix_corrupt() || self.sealed || self.uncertain_backings.contains(&id)
            || self.backings[&id].end_unobserved_ticks.is_some()
        {
            totals.unknown_known_capacity += u128::from(capacity);
            return;
        }
        let mut unused = u128::from(capacity);
        for lease_id in self.occupied_ranges.range((id, 0)..=(id, u64::MAX)).map(|(_, lease)| lease) {
            let bytes = u128::from(self.leases[lease_id].bytes);
            unused -= bytes;
            match self.lease_state(*lease_id) {
                State::Active => totals.active += bytes,
                State::ListHeld => totals.list_held += bytes,
                State::Retired => totals.retired += bytes,
                State::PoolIdle => totals.pool_idle += bytes,
                _ => totals.unknown_known_capacity += bytes,
            }
        }
        totals.pool_idle += unused;
    }
}


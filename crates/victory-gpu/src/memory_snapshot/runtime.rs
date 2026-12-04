//! Opt-in scalar hooks. No resource ownership, driver queries, worker or file I/O.

use super::*;
use std::{collections::HashMap, sync::{OnceLock, atomic::AtomicBool}};

const SHARDS: usize = 64;
const LANE_LIMIT: usize = 1024;
const NATIVE_LANE_LIMIT: usize = 1024;
pub const PENDING_LIMIT: usize = SHARDS * LANE_LIMIT;
static FEED: OnceLock<Feed> = OnceLock::new();

struct NativeShard {
    entries: Mutex<HashMap<usize, LeaseId>>,
    valid: AtomicBool,
}

struct Feed {
    queues: [Mutex<Vec<Record>>; SHARDS],
    published: AtomicU64,
    native: [NativeShard; SHARDS],
    association_failures: AtomicU64,
    active: AtomicBool,
    lost: AtomicU64,
}
static IDS: AtomicU64 = AtomicU64::new(1);
static THREADS: AtomicU64 = AtomicU64::new(1);
thread_local! { static THREAD: u64 = THREADS.fetch_add(1, Ordering::Relaxed); }

pub(crate) fn enabled() -> bool {
    FEED.get().is_some_and(|feed| feed.active.load(Ordering::Acquire))
}

/// Cold entry, after the destination has been checked. One window per process.
pub fn begin_capture() -> bool {
    if FEED.get().is_some() {
        return false;
    }
    FEED.set(new_feed()).is_ok()
}

pub fn capture_clock_ticks() -> u64 {
    crate::diagnostics::qpc()
}

pub fn stop_capture() {
    if let Some(feed) = FEED.get() {
        feed.active.store(false, Ordering::Release);
    }
}

fn new_feed() -> Feed {
    Feed {
        queues: std::array::from_fn(|_| Mutex::new(Vec::with_capacity(LANE_LIMIT))),
        published: AtomicU64::new(0),
        native: std::array::from_fn(|_| NativeShard {
            entries: Mutex::new(HashMap::with_capacity(NATIVE_LANE_LIMIT)),
            valid: AtomicBool::new(true),
        }),
        association_failures: AtomicU64::new(0),
        active: AtomicBool::new(true),
        lost: AtomicU64::new(0),
    }
}

/// Reads a published sequence cut. A producer that reserved sequence
/// numbers holds its lane until it has written the batch. Only the reader
/// waits for a lane, and only below the cut.
pub fn drain_capture(batch: &mut Vec<Record>, stop: bool) -> (u64, u64, u64, u64) {
    let Some(feed) = FEED.get() else { return (0, 0, 0, crate::diagnostics::qpc()) };
    drain(feed, batch, stop)
}

fn drain(feed: &Feed, batch: &mut Vec<Record>, stop: bool) -> (u64, u64, u64, u64) {
    if stop {
        feed.active.store(false, Ordering::Release);
    }
    assert!(batch.is_empty() && batch.capacity() >= PENDING_LIMIT);
    let cut = if stop { u64::MAX } else { feed.published.load(Ordering::Acquire) };
    let ticks = crate::diagnostics::qpc();
    for lane in &feed.queues {
        let mut queue = lane.lock().unwrap_or_else(|e| e.into_inner());
        let count = queue.partition_point(|record| record.sequence <= cut);
        batch.extend(queue.drain(..count));
    }
    batch.sort_unstable_by_key(|record| record.sequence);
    let published = if stop { feed.published.load(Ordering::Acquire) } else { cut };
    (published, feed.lost.load(Ordering::Relaxed), feed.association_failures.load(Ordering::Relaxed), ticks)
}

pub fn identity() -> Identity {
    let clock = crate::diagnostics::session();
    Identity {
        session_id: clock.id.clone(),
        pid: clock.pid,
        process_start_filetime: clock.process_start_filetime,
        qpc_frequency: crate::diagnostics::qpc_frequency(),
    }
}

fn write(events: &[Event]) {
    let Some(feed) = FEED.get().filter(|feed| feed.active.load(Ordering::Acquire)) else { return };
    let ticks = crate::diagnostics::qpc();
    let written = THREAD.try_with(|&thread| try_record(feed, thread, ticks, events));
    if !matches!(written, Ok(true)) {
        feed.lost.fetch_add(events.len() as u64, Ordering::Relaxed);
    }
}

fn try_record(feed: &Feed, thread: u64, ticks: u64, events: &[Event]) -> bool {
    let Ok(mut queue) = feed.queues[thread as usize % SHARDS].try_lock() else { return false };
    if !feed.active.load(Ordering::Acquire) { return true; }
    if events.len() > LANE_LIMIT - queue.len() { return false; }
    let before = feed.published.fetch_add(events.len() as u64, Ordering::AcqRel);
    queue.extend(events.iter().enumerate().map(|(n, &event)| Record {
        sequence: before + n as u64 + 1, ticks, thread, event,
    }));
    true
}

fn id() -> u64 {
    IDS.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy)]
pub(crate) enum Storage {
    Absent,
    Unresolved,
    Dedicated(Option<Capacity>),
    PrivateRequest(u64),
    Pooled(LeaseId),
}

pub(crate) struct Observation {
    resource: ResourceId,
    primary: Option<BackingId>,
    cpu: Option<BackingId>,
    primary_lease: Option<LeaseId>,
    cpu_lease: Option<LeaseId>,
    owner_removed: AtomicBool,
}

struct Batch {
    events: [Event; 8],
    len: usize,
}

impl Batch {
    fn push(&mut self, event: Event) {
        self.events[self.len] = event;
        self.len += 1;
    }

    fn write(self) {
        write(&self.events[..self.len]);
    }
}

impl Observation {
    pub(crate) fn new(
        owner: Owner,
        wrapper_serial: u64,
        logical_bytes: Option<u64>,
        primary: Storage,
        cpu: Storage,
    ) -> Option<Self> {
        if !enabled() {
            return None;
        }
        let resource = ResourceId(id());
        let created = Event::LogicalCreated {
            id: resource,
            owner,
            logical_bytes,
            wrapper_serial,
        };
        let mut batch = Batch {
            events: [created; 8],
            len: 1,
        };
        let mut add = |side, storage| {
            let capacity = match storage {
                Storage::Absent => return (None, None),
                Storage::Unresolved => {
                    batch.push(Event::Unresolved { resource, side });
                    return (None, None);
                }
                Storage::Pooled(lease) => {
                    batch.push(Event::Pool(PoolEvent::Bound { lease, resource, side }));
                    return (None, Some(lease));
                }
                Storage::Dedicated(capacity) => capacity,
                Storage::PrivateRequest(bytes) => private_capacity(bytes),
            };
            let backing = BackingId(id());
            batch.push(Event::BackingCreated {
                id: backing,
                owner,
                all_holds_observed: false,
            });
            if let Some(capacity) = capacity {
                batch.push(Event::CapacityConfirmed {
                    id: backing,
                    capacity,
                });
            }
            batch.push(Event::Related {
                resource,
                side,
                backing,
            });
            (Some(backing), None)
        };
        let (primary, primary_lease) = add(Side::Primary, primary);
        let (cpu, cpu_lease) = add(Side::CpuMirror, cpu);
        batch.push(Event::HoldAdded {
            resource,
            holder: Holder::Owner,
        });
        batch.write();
        Some(Self {
            resource,
            primary,
            cpu,
            primary_lease,
            cpu_lease,
            owner_removed: AtomicBool::new(false),
        })
    }

    pub(crate) fn idle(&self, idle: bool) {
        logical_idle(self.resource, idle);
    }

    pub(crate) fn resource(&self) -> ResourceId { self.resource }

    pub(crate) fn cpu(&self) -> Option<BackingId> {
        self.cpu
    }

    pub(crate) fn recordable_resource(&self) -> Option<ResourceId> {
        (self.cpu.is_some() || self.cpu_lease.is_some() || self.primary_lease.is_some()).then_some(self.resource)
    }

    /// The publishing cache/registry no longer owns the wrapper. Other
    /// references can keep it alive until its real destructor.
    pub(crate) fn retire(&self) {
        if self.owner_removed.swap(true, Ordering::Relaxed) {
            return;
        }
        let removed = Event::HoldRemoved {
            resource: self.resource,
            holder: Holder::Owner,
        };
        let mut batch = Batch {
            events: [removed; 8],
            len: 1,
        };
        for backing in [self.primary, self.cpu].into_iter().flatten() {
            batch.push(Event::Retired { id: backing });
        }
        batch.write();
    }
}

impl Drop for Observation {
    fn drop(&mut self) {
        let resource = self.resource;
        let ended = Event::LogicalEnded { resource };
        let mut batch = Batch {
            events: [ended; 8],
            len: 0,
        };
        if !*self.owner_removed.get_mut() {
            batch.push(Event::HoldRemoved {
                resource,
                holder: Holder::Owner,
            });
        }
        for (side, backing) in [(Side::Primary, self.primary), (Side::CpuMirror, self.cpu)] {
            if let Some(backing) = backing {
                batch.push(Event::Unrelated {
                    resource,
                    side,
                    backing,
                });
            }
        }
        for (side, lease) in [(Side::Primary, self.primary_lease), (Side::CpuMirror, self.cpu_lease)] {
            if let Some(lease) = lease {
                batch.push(Event::Pool(PoolEvent::Unbound { lease, resource, side }));
            }
        }
        batch.push(ended);
        if let Some(id) = self.primary {
            batch.push(Event::EndUnobserved { id });
        }
        batch.write();
    }
}

pub(crate) fn list_id() -> u64 {
    if enabled() { id() } else { 0 }
}

pub(crate) fn recording_event(event: RecordingEvent) {
    write(&[Event::Recording(event)]);
}

/// The process-wide Host owns this one DIRECT completion fence. This
/// diagnostic namespace never identifies any other fence as its member.
pub(crate) fn direct_point(value: u64) -> FencePoint {
    FencePoint { fence: 1, value }
}

#[derive(Default)]
pub(crate) struct RecordingTrace {
    active: Option<RecordingId>,
    releasing: bool,
}

impl RecordingTrace {
    pub(crate) fn hold(&mut self, list: u64, resource: ResourceId) -> u64 {
        if let Some(recording) = self.active {
            write(&[Event::HoldAdded {
                resource,
                holder: recording.holder(),
            }]);
            return recording.generation;
        }
        let recording = RecordingId {
            list,
            generation: id(),
        };
        self.active = Some(recording);
        write(&[
            Event::Recording(RecordingEvent::Started(recording)),
            Event::HoldAdded {
                resource,
                holder: recording.holder(),
            },
        ]);
        recording.generation
    }

    pub(crate) fn begin_release(&mut self) {
        if !self.releasing
            && let Some(recording) = self.active
        {
            self.releasing = true;
            recording_event(RecordingEvent::ReleaseStarted(recording));
        }
    }

    pub(crate) fn finish_release(&mut self) {
        if let Some(recording) = self.active.take() {
            recording_event(RecordingEvent::Released(recording));
        }
        self.releasing = false;
    }
}

impl Drop for RecordingTrace {
    fn drop(&mut self) {
        self.finish_release();
    }
}

pub(crate) fn heap(kind: HeapKind, bytes: u64) -> Option<BackingId> {
    if !enabled() { return None; }
    let id = BackingId(id());
    pool_event(PoolEvent::HeapCreated { id, kind, bytes });
    Some(id)
}

pub(crate) fn lease(parent: BackingId, offset: u64, bytes: u64) -> Option<LeaseId> {
    if !enabled() { return None; }
    let id = LeaseId(id());
    pool_event(PoolEvent::LeaseAcquired { id, parent, offset, bytes });
    Some(id)
}

pub(crate) fn pool_event(event: PoolEvent) {
    write(&[Event::Pool(event)]);
}

fn native_shard(feed: &Feed, raw: usize) -> &NativeShard {
    let key = (raw >> 4) ^ (raw >> 16) ^ (raw >> 27);
    &feed.native[key % SHARDS]
}

fn update_native(raw: usize, operation: impl FnOnce(&mut HashMap<usize, LeaseId>) -> bool) {
    let Some(feed) = FEED.get().filter(|feed| feed.active.load(Ordering::Acquire)) else { return };
    let shard = native_shard(feed, raw);
    if !shard.valid.load(Ordering::Acquire) {
        return;
    }
    let success = match shard.entries.try_lock() {
        Ok(mut native) if shard.valid.load(Ordering::Acquire) => operation(&mut native),
        _ => false,
    };
    if !success {
        // A missed removal can leave an address that will be recycled. Never
        // look up another address in this capture after a failed update.
        if shard.valid.swap(false, Ordering::AcqRel) {
            feed.association_failures.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(crate) fn attach_native(raw: usize, lease: LeaseId) {
    update_native(raw, |map| {
        map.len() < NATIVE_LANE_LIMIT && !map.contains_key(&raw) && map.insert(raw, lease).is_none()
    });
}

pub(crate) fn detach_native(raw: usize, lease: LeaseId) {
    update_native(raw, |map| map.remove(&raw) == Some(lease));
}

pub(crate) fn native_storage(raw: usize) -> Storage {
    let Some(feed) = FEED.get().filter(|feed| feed.active.load(Ordering::Acquire)) else { return Storage::Unresolved };
    let shard = native_shard(feed, raw);
    let Ok(map) = shard.entries.try_lock() else { return Storage::Unresolved };
    if !shard.valid.load(Ordering::Acquire) { return Storage::Unresolved; }
    map.get(&raw).copied().map_or(Storage::Unresolved, Storage::Pooled)
}

pub(crate) fn logical_idle(resource: ResourceId, idle: bool) {
    write(&[Event::LogicalIdle { resource, idle }]);
}

pub(crate) fn native_logical(owner: Owner, raw: usize, requested: u64) -> Option<Observation> {
    Observation::new(owner, 0, Some(requested), native_storage(raw), Storage::Absent)
}

fn private_capacity(requested: u64) -> Option<Capacity> {
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    static PAGE_SIZE: OnceLock<u64> = OnceLock::new();
    let page = *PAGE_SIZE.get_or_init(|| {
        let mut info = SYSTEM_INFO::default();
        // SAFETY: the OS receives a writable SYSTEM_INFO.
        unsafe { GetSystemInfo(&mut info) };
        u64::from(info.dwPageSize)
    });
    let bytes = requested.checked_next_multiple_of(page)?;
    Some(Capacity {
        bytes,
        kind: CapacityKind::PrivateCommit,
    })
}

pub(crate) fn private_free(id: BackingId, succeeded: bool) {
    let event = if succeeded {
        Event::BackingReleased { id }
    } else {
        Event::EndUnobserved { id }
    };
    write(&[event]);
}

#[cfg(test)]
#[test]
fn sharded_feed_drains_a_contiguous_cut_and_rejects_an_oversized_group() {
    let feed = new_feed();
    let event = Event::Pool(PoolEvent::HeapCreated { id: BackingId(1), kind: HeapKind::Shared, bytes: 64 });
    assert!(!try_record(&feed, 1, 1, &vec![event; LANE_LIMIT + 1]));
    assert!(try_record(&feed, 2, 2, &[event]));
    assert!(try_record(&feed, 1, 3, &[event]));
    let mut batch = Vec::with_capacity(PENDING_LIMIT);
    assert_eq!(drain(&feed, &mut batch, false).0, 2);
    assert_eq!(batch.iter().map(|record| (record.sequence, record.thread)).collect::<Vec<_>>(), [(1, 2), (2, 1)]);
    batch.clear();
    assert_eq!(drain(&feed, &mut batch, true).0, 2);
    assert!(try_record(&feed, 3, 4, &[event]));
    assert_eq!(drain(&feed, &mut batch, true).0, 2);
    assert!(batch.is_empty());
}

#[cfg(test)]
#[test]
fn disabled_runtime_does_not_allocate_observation_ids() {
    assert!(!enabled());
    assert_eq!(list_id(), 0);
    assert!(heap(HeapKind::Shared, 64).is_none());
    assert!(lease(BackingId(1), 0, 64).is_none());
    assert!(native_logical(Owner::Scratch, 1, 64).is_none());
}

#[cfg(test)]
#[test]
fn private_request_rounds_to_the_host_page() {
    let page = private_capacity(1).unwrap().bytes;
    assert!(page.is_power_of_two());
    assert_eq!(
        private_capacity(page + 1),
        Some(Capacity {
            bytes: 2 * page,
            kind: CapacityKind::PrivateCommit
        })
    );
}

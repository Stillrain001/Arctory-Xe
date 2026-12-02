//! Fixed-capacity, single-producer channels. The registry serialises
//! registration and consumption only. Producers and freezing never lock it.

use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex};

use super::snapshot::{JournalSnapshot, ThreadInfo, ThreadSnapshot};
use super::{DiagnosticEvent, EventId, EventKind, EventObject, ThreadInstanceId, Timestamp};

const CLOSED: u64 = 1 << 63;
const WRITING: u64 = 1 << 62;
const POSITION: u64 = WRITING - 1;
const EVENT_WORDS: usize = DiagnosticEvent::WIRE_SIZE / 8;
const SLOT_WORDS: usize = EVENT_WORDS + 3;
const _: () = assert!(DiagnosticEvent::WIRE_SIZE.is_multiple_of(8));

struct Slot([AtomicU64; SLOT_WORDS]);

impl Slot {
    fn new() -> Self {
        Self(std::array::from_fn(|_| AtomicU64::new(0)))
    }

    #[cfg(test)]
    fn write(&self, event: DiagnosticEvent) {
        self.write_payload(event, [0; 3]);
    }

    fn write_payload(&self, event: DiagnosticEvent, payload: [u64; 3]) {
        for (dst, word) in self.0.iter().zip(event.to_bytes().as_chunks::<8>().0) {
            dst.store(u64::from_le_bytes(*word), Relaxed);
        }
        for (dst, word) in self.0[EVENT_WORDS..].iter().zip(payload) {
            dst.store(word, Relaxed);
        }
    }

    fn read(&self) -> (DiagnosticEvent, [u64; 3]) {
        let mut bytes = [0; DiagnosticEvent::WIRE_SIZE];
        for (dst, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(&self.0) {
            *dst = word.load(Relaxed).to_le_bytes();
        }
        let event = DiagnosticEvent::from_bytes(&bytes).expect("the ring only publishes encoded diagnostic events");
        (event, std::array::from_fn(|i| self.0[EVENT_WORDS + i].load(Relaxed)))
    }
}

#[repr(align(64))]
struct Channel {
    // The low bits are the published position. WRITING exposes an
    // unfinished reservation without advancing that position.
    head: AtomicU64,
    tail: AtomicU64,
    full: AtomicU64,
    exited: AtomicBool,
    slots: Box<[Slot]>,
}

impl Channel {
    fn new(capacity: usize) -> Result<Self, JournalConfigError> {
        let mut slots = Vec::new();
        slots.try_reserve_exact(capacity).map_err(|_| JournalConfigError::AllocationFailed)?;
        slots.resize_with(capacity, Slot::new);
        Ok(Self {
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            full: AtomicU64::new(0),
            exited: AtomicBool::new(false),
            slots: slots.into_boxed_slice(),
        })
    }

    fn freeze(&self) {
        self.head.fetch_or(CLOSED, AcqRel);
        self.full.fetch_or(CLOSED, AcqRel);
    }

    fn slot(&self, position: u64) -> &Slot {
        &self.slots[position as usize & (self.slots.len() - 1)]
    }

    fn reserve(&self) -> Result<u64, PublishError> {
        let head = self.head.load(Relaxed);
        if head & CLOSED != 0 {
            return Err(PublishError::Frozen);
        }
        debug_assert_eq!(head & WRITING, 0);
        let unread = head.wrapping_sub(self.tail.load(Acquire)) & POSITION;
        if unread == self.slots.len() as u64 {
            return self.count_full();
        }
        self.head
            .compare_exchange(head, head | WRITING, Relaxed, Relaxed)
            .map(|_| head)
            .map_err(|_| PublishError::Frozen)
    }

    fn count_full(&self) -> Result<u64, PublishError> {
        // Once frozen this counter is stable, even if a producer was
        // preempted just after discovering a full channel.
        match self.full.fetch_update(Relaxed, Relaxed, |count| {
            (count & CLOSED == 0).then(|| (count + 1).min(CLOSED - 1))
        }) {
            Ok(_) => Err(PublishError::Full),
            Err(_) => Err(PublishError::Frozen),
        }
    }

    fn commit(&self, position: u64) -> Result<(), PublishError> {
        // The same atomic decides whether the commit or freeze won. Freezing
        // keeps WRITING as evidence and leaves the slot outside the FIFO.
        self.head
            .compare_exchange(position | WRITING, (position + 1) & POSITION, Release, Relaxed)
            .map(|_| ())
            .map_err(|_| PublishError::Frozen)
    }

    fn cancel(&self, position: u64) {
        let _ = self.head.compare_exchange(position | WRITING, position, Relaxed, Relaxed);
    }

    fn capture(&self, thread: ThreadInfo, consume: bool) -> ThreadSnapshot {
        // If the owner exited, all its publications precede this observation.
        let exited = self.exited.load(Acquire);
        let head = self.head.load(Acquire);
        let end = head & POSITION;
        let tail = self.tail.load(Relaxed);
        let len = (end.wrapping_sub(tail) & POSITION) as usize;
        let (events, payloads) = (0..len).map(|offset| self.slot(tail + offset as u64).read()).unzip();
        if consume {
            // No producer may reuse these slots until their reads finish.
            self.tail.store(end, Release);
        }
        ThreadSnapshot {
            thread,
            exited,
            dropped_full: self.full.load(Relaxed) & !CLOSED,
            incomplete_at_freeze: head & (CLOSED | WRITING) == (CLOSED | WRITING),
            events,
            payloads,
        }
    }
}

struct Registry {
    owners: Vec<Option<ThreadInfo>>,
    rejected_registrations: u64,
    reclaimed_threads: u64,
    reclaimed_full_drops: u64,
    reclaimed_incomplete: u64,
}

struct Inner {
    channels: Vec<Channel>,
    registry: Mutex<Registry>,
    closing: AtomicBool,
    frozen: AtomicBool,
    unregistered: AtomicU64,
}

/// An independent collector with a fixed pool of per-thread buffers.
pub struct Journal(Arc<Inner>);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JournalConfigError {
    InvalidCapacity,
    AllocationFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegisterError {
    Frozen,
    NoFreeChannel,
    IdExhausted,
    Busy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublishError {
    Frozen,
    Full,
    IdExhausted,
}

impl Journal {
    /// Preallocates all buffers. Channel capacity is a nonzero power of
    /// two so indices remain valid across position-counter wrap.
    pub fn new(max_threads: u32, events_per_thread: u32) -> Result<Self, JournalConfigError> {
        if max_threads == 0 || !events_per_thread.is_power_of_two() {
            return Err(JournalConfigError::InvalidCapacity);
        }
        let mut channels = Vec::new();
        let mut owners = Vec::new();
        channels.try_reserve_exact(max_threads as usize).map_err(|_| JournalConfigError::AllocationFailed)?;
        owners.try_reserve_exact(max_threads as usize).map_err(|_| JournalConfigError::AllocationFailed)?;
        for _ in 0..max_threads {
            channels.push(Channel::new(events_per_thread as usize)?);
            owners.push(None);
        }
        // Initialise the shared clock before any producer can record.
        let _ = Timestamp::now();
        Ok(Self(Arc::new(Inner {
            channels,
            registry: Mutex::new(Registry {
                owners,
                rejected_registrations: 0,
                reclaimed_threads: 0,
                reclaimed_full_drops: 0,
                reclaimed_incomplete: 0,
            }),
            closing: AtomicBool::new(false),
            frozen: AtomicBool::new(false),
            unregistered: AtomicU64::new(0),
        })))
    }

    /// Called once by the thread that will own this producer. OS TID is
    /// optional metadata from the caller and may be reused.
    pub fn register_current(&self, os_tid: Option<u32>) -> Result<Producer, RegisterError> {
        #[cfg(all(test, windows, feature = "diagnostics"))]
        super::direct_host::removal_guard::assert_outside("thread registration");
        let mut registry = self.0.registry.lock().unwrap_or_else(|e| e.into_inner());
        self.register(&mut registry, os_tid)
    }

    /// First-use registration for callers that cannot wait for a consumer.
    pub fn try_register_current(&self, os_tid: Option<u32>) -> Result<Producer, RegisterError> {
        #[cfg(all(test, windows, feature = "diagnostics"))]
        super::direct_host::removal_guard::assert_outside("thread registration");
        let mut registry = match self.0.registry.try_lock() {
            Ok(registry) => registry,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(RegisterError::Busy),
        };
        self.register(&mut registry, os_tid)
    }

    fn register(&self, registry: &mut Registry, os_tid: Option<u32>) -> Result<Producer, RegisterError> {
        if self.0.closing.load(Acquire) {
            return Err(RegisterError::Frozen);
        }
        let Some(index) = registry.owners.iter().position(Option::is_none) else {
            registry.rejected_registrations = registry.rejected_registrations.saturating_add(1);
            return Err(RegisterError::NoFreeChannel);
        };
        let id = ThreadInstanceId::allocate().ok_or(RegisterError::IdExhausted)?;
        let thread = ThreadInfo { id, os_tid };
        let channel = &self.0.channels[index];
        channel.full.fetch_and(CLOSED, Relaxed);
        channel.exited.store(false, Relaxed);
        registry.owners[index] = Some(thread);
        Ok(Producer { inner: self.0.clone(), index, thread, affinity: PhantomData })
    }

    /// Stops new publication. An overlapping producer either commits before
    /// its channel closes or loses its reservation. No writer is waited for.
    pub fn freeze(&self) {
        self.0.closing.store(true, Release);
        for channel in &self.0.channels {
            channel.freeze();
        }
        self.0.unregistered.fetch_or(CLOSED, AcqRel);
        self.0.frozen.store(true, Release);
    }

    /// Report an attempted publication without a producer channel.
    pub fn note_unregistered(&self) {
        let _ = self.0.unregistered.fetch_update(Relaxed, Relaxed, |count| {
            (count & CLOSED == 0).then(|| (count + 1).min(CLOSED - 1))
        });
    }

    /// Copies the unread events. While running this observes channels one
    /// at a time. Freeze first for a stable cut of their committed events.
    pub fn snapshot(&self) -> JournalSnapshot {
        #[cfg(all(test, windows, feature = "diagnostics"))]
        super::direct_host::removal_guard::assert_outside("snapshot");
        let mut registry = self.0.registry.lock().unwrap_or_else(|e| e.into_inner());
        self.capture(&mut registry, false)
    }

    /// Takes unread events and reclaims exited channels. Persist each
    /// returned snapshot if their events and per-thread statistics are needed.
    pub fn drain(&self) -> JournalSnapshot {
        #[cfg(all(test, windows, feature = "diagnostics"))]
        super::direct_host::removal_guard::assert_outside("drain");
        let mut registry = self.0.registry.lock().unwrap_or_else(|e| e.into_inner());
        self.capture(&mut registry, true)
    }

    /// Capture without blocking if another reader owns the registry.
    pub fn try_snapshot(&self) -> Option<JournalSnapshot> {
        #[cfg(all(test, windows, feature = "diagnostics"))]
        super::direct_host::removal_guard::assert_outside("try_snapshot");
        let mut registry = match self.0.registry.try_lock() {
            Ok(registry) => registry,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        Some(self.capture(&mut registry, false))
    }

    #[cfg(all(test, windows, feature = "diagnostics"))]
    pub(crate) fn with_removal_test_registry_held(&self, test: impl FnOnce()) {
        let _registry = self.0.registry.lock().unwrap();
        test();
    }

    fn capture(&self, registry: &mut Registry, consume: bool) -> JournalSnapshot {
        let mut snapshot = JournalSnapshot {
            frozen: self.0.frozen.load(Acquire),
            reclaimed_threads: registry.reclaimed_threads,
            reclaimed_full_drops: registry.reclaimed_full_drops,
            reclaimed_incomplete: registry.reclaimed_incomplete,
            rejected_registrations: registry.rejected_registrations,
            unregistered_events: self.0.unregistered.load(Relaxed) & !CLOSED,
            threads: Vec::new(),
        };
        for index in 0..registry.owners.len() {
            let Some(thread) = registry.owners[index] else { continue };
            let captured = self.0.channels[index].capture(thread, consume);
            if consume && captured.exited {
                registry.owners[index] = None;
                registry.reclaimed_threads = registry.reclaimed_threads.saturating_add(1);
                registry.reclaimed_full_drops = registry.reclaimed_full_drops.saturating_add(captured.dropped_full);
                registry.reclaimed_incomplete = registry.reclaimed_incomplete.saturating_add(u64::from(captured.incomplete_at_freeze));
            }
            snapshot.threads.push(captured);
        }
        snapshot
    }
}

/// One producer, bound to its registering thread by its type. Creates no
/// event after a rejected reservation and performs no allocations on record.
pub struct Producer {
    inner: Arc<Inner>,
    index: usize,
    thread: ThreadInfo,
    affinity: PhantomData<Rc<()>>,
}

impl Producer {
    pub const fn thread(&self) -> ThreadInfo {
        self.thread
    }

    fn channel(&self) -> &Channel {
        &self.inner.channels[self.index]
    }

    pub fn record(
        &mut self,
        kind: EventKind,
        object: Option<EventObject>,
        related: Option<EventId>,
    ) -> Result<EventId, PublishError> {
        self.record_payload(kind, object, related, [0; 3])
    }

    pub(super) fn record_payload(
        &mut self, kind: EventKind, object: Option<EventObject>, related: Option<EventId>, payload: [u64; 3],
    ) -> Result<EventId, PublishError> {
        if self.inner.closing.load(Acquire) {
            return Err(PublishError::Frozen);
        }
        let channel = self.channel();
        let position = channel.reserve()?;
        let Some(event) = DiagnosticEvent::new(kind, Timestamp::now(), self.thread.id, object, related) else {
            channel.cancel(position);
            return Err(PublishError::IdExhausted);
        };
        channel.slot(position).write_payload(event, payload);
        channel.commit(position)?;
        Ok(event.id())
    }
}

impl Drop for Producer {
    fn drop(&mut self) {
        self.channel().exited.store(true, Release);
    }
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;

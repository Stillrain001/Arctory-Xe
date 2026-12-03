//! Main DIRECT queue instrumentation. COM addresses are temporary lookup
//! keys for live owners. They never enter the event stream.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};

use windows::Win32::Graphics::Direct3D12::{ID3D12CommandList, ID3D12CommandQueue, ID3D12Fence, ID3D12GraphicsCommandList};
use windows::core::{Interface, Result as WindowsResult};

use super::{
    CheckpointError, CommandListIdentity, CommandListId, CommandListRecording, DirectKind, EventId, EventObject,
    ExecuteBatchId, FenceId, Journal, JournalSnapshot, Observation, Producer, QueueId,
    QueueWaitSource, RecordingGeneration, RollingStats, Timestamp, WaitOutcome,
};

use super::recording::{RecordingState, Transition, observe_bound};

const LANES: u32 = 64;
const SLOTS: u32 = 4096;
const PROBES: usize = 16;
const DIRECT: u64 = 0;
const NO_VALUE: u64 = 0;
static JOURNAL: OnceLock<Option<Journal>> = OnceLock::new();
static MAIN_QUEUE: OnceLock<(usize, QueueId)> = OnceLock::new();
// Zero means no report. The presence bit leaves all 32 HRESULT bits intact.
const REMOVAL_REPORTED: u64 = 1 << 32;
static FIRST_REMOVAL: AtomicU64 = AtomicU64::new(0);

mod producer_tls {
    use std::cell::RefCell;
    use std::thread::AccessError;

    use super::Producer;

    thread_local! { static PRODUCER: RefCell<Option<Producer>> = const { RefCell::new(None) }; }

    #[cfg(test)]
    thread_local! { pub(super) static ACCESSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

    pub(super) fn try_with<R>(f: impl FnOnce(&RefCell<Option<Producer>>) -> R) -> Result<R, AccessError> {
        #[cfg(test)]
        {
            super::removal_guard::assert_outside("Producer TLS access");
            ACCESSED.set(true);
        }
        PRODUCER.try_with(f)
    }
}

fn journal() -> Option<&'static Journal> {
    JOURNAL.get()?.as_ref()
}

/// First DIRECT device-removal HRESULT captured in this process. It lives
/// outside the event stream and is not included in journal snapshots.
pub fn direct_device_removed_hresult() -> Option<u32> {
    let value = FIRST_REMOVAL.load(Acquire);
    (value & REMOVAL_REPORTED != 0).then_some(value as u32)
}

/// Live retention counters, queried by an explicit consumer.
pub fn direct_rolling_stats() -> Option<super::RollingStats> {
    journal().map(Journal::rolling_stats)
}

pub fn snapshot_direct_queue() -> Option<JournalSnapshot> {
    journal().map(Journal::snapshot)
}

pub fn drain_direct_queue() -> Option<JournalSnapshot> {
    journal().map(Journal::drain)
}

pub fn freeze_direct_queue() -> Option<JournalSnapshot> {
    let journal = journal()?;
    journal.freeze();
    journal.try_snapshot()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RemovalObservation {
    pub hresult: Option<u32>,
    pub hresult_read: Timestamp,
    pub frozen: bool,
    pub frozen_read: Timestamp,
}

pub struct DirectCheckpoint {
    pub snapshot: JournalSnapshot,
    pub stats: RollingStats,
    pub before: RemovalObservation,
    pub after: RemovalObservation,
}

impl DirectCheckpoint {
    /// A change or mismatch across individually sampled fields warrants
    /// caution. An unchanged sample is still not an atomic observation.
    pub fn removal_race_possible(&self) -> bool {
        let before = self.before;
        let after = self.after;
        before.hresult != after.hresult
            || before.frozen != after.frozen
            || before.hresult.is_some() != before.frozen
            || after.hresult.is_some() != after.frozen
            || self.snapshot.frozen != after.frozen
            || self.stats.frozen != after.frozen
    }
}

/// Cold, non-consuming checkpoint. This does not initiate device removal or freeze.
pub fn try_direct_checkpoint() -> Result<DirectCheckpoint, CheckpointError> {
    capture_checkpoint(journal(), direct_device_removed_hresult)
}

fn capture_checkpoint(
    journal: Option<&Journal>,
    read_hresult: impl Fn() -> Option<u32>,
) -> Result<DirectCheckpoint, CheckpointError> {
    let journal = journal.ok_or(CheckpointError::NotReady)?;
    let observe = || {
        let hresult = read_hresult();
        let hresult_read = Timestamp::now();
        let frozen = journal.is_frozen();
        RemovalObservation { hresult, hresult_read, frozen, frozen_read: Timestamp::now() }
    };
    let before = observe();
    let (snapshot, stats) = journal.try_checkpoint()?;
    let after = observe();
    Ok(DirectCheckpoint { snapshot, stats, before, after })
}

#[cfg(test)]
mod checkpoint_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn uninitialised_and_busy_checkpoints_return_without_consuming() {
        let journal = Journal::new_rolling(1, 4).unwrap();
        let mut producer = journal.register_current(None).unwrap();
        let id = producer.direct(DirectKind::QueueCreated, None, None, [0; 3]).unwrap();
        assert_eq!(capture_checkpoint(None, || panic!("no journal")).err(), Some(CheckpointError::NotReady));
        journal.with_removal_test_registry_held(|| {
            assert_eq!(capture_checkpoint(Some(&journal), || None).err(), Some(CheckpointError::Busy));
        });
        for _ in 0..2 {
            let checkpoint = capture_checkpoint(Some(&journal), || None).unwrap();
            assert_eq!(checkpoint.snapshot.threads[0].events[0].id(), id);
            assert_eq!(checkpoint.stats.retained, 1);
            assert!(!checkpoint.removal_race_possible());
        }
        assert_eq!(journal.drain().threads[0].events[0].id(), id);
    }

    #[test]
    fn checkpoint_records_overlap_with_freeze_and_preserves_raw_hresult() {
        let journal = Journal::new_rolling(1, 2).unwrap();
        let mut producer = journal.register_current(None).unwrap();
        for _ in 0..3 {
            producer.direct(DirectKind::QueueCreated, None, None, [0; 3]).unwrap();
        }
        let first = Cell::new(true);
        let capture = capture_checkpoint(Some(&journal), || {
            if first.replace(false) {
                None
            } else {
                journal.freeze();
                Some(0x887a_0006)
            }
        }).unwrap();
        assert_eq!(capture.stats.overwritten, 1);
        assert!(!capture.snapshot.frozen);
        assert!(capture.after.frozen);
        assert!(capture.before.hresult_read.ticks() <= capture.before.frozen_read.ticks());
        assert!(capture.before.frozen_read.ticks() <= capture.after.hresult_read.ticks());
        assert!(capture.after.hresult_read.ticks() <= capture.after.frozen_read.ticks());
        assert_eq!(capture.after.hresult, Some(0x887a_0006));
        assert!(capture.removal_race_possible());
        let frozen = capture_checkpoint(Some(&journal), || Some(0x887a_0006)).unwrap();
        assert!(frozen.snapshot.frozen);
        assert!(!frozen.removal_race_possible());
        assert_eq!(frozen.snapshot.threads[0].events.len(), 2);
    }
}

fn publish(
    kind: DirectKind, object: Option<EventObject>, related: Option<EventId>, payload: [u64; 3],
) -> Option<EventId> {
    let journal = journal()?;
    match producer_tls::try_with(|slot| {
        let mut slot = slot.try_borrow_mut().ok()?;
        if slot.is_none() {
            // SAFETY: this Win32 query reads only the calling thread's TID.
            let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
            *slot = journal.try_register_current(Some(tid)).ok();
        }
        slot.as_mut().map(|p| p.direct(kind, object, related, payload))
    }) {
        Ok(Some(result)) => {
            let event = result.ok()?;
            crate::timeline::correlation::mark("DirectJournalEvent", event.get(), kind as u64);
            Some(event)
        }
        _ => {
            journal.note_unregistered();
            None
        }
    }
}

struct Slot {
    key: AtomicUsize,
    id: AtomicU64,
    value: AtomicU64,
    dred_number: AtomicU64,
    recording: RecordingState,
}

impl Slot {
    const fn empty() -> Self {
        Self { key: AtomicUsize::new(0), id: AtomicU64::new(0), value: AtomicU64::new(0), dred_number: AtomicU64::new(0), recording: RecordingState::empty() }
    }
}

struct Table<const N: usize>([Slot; N]);

impl<const N: usize> Table<N> {
    const fn new() -> Self {
        assert!(N.is_power_of_two() && N >= PROBES);
        Self([const { Slot::empty() }; N])
    }

    fn candidates(&'static self, key: usize) -> impl Iterator<Item = &'static Slot> {
        let start = (key >> 4).wrapping_mul(0x9e3779b1) ^ (key >> 17);
        (0..PROBES).map(move |i| &self.0[(start.wrapping_add(i)) & (N - 1)])
    }

    fn insert(&'static self, key: usize, id: u64, value: u64, dred_number: u64) -> Option<Lease> {
        for slot in self.candidates(key) {
            // Live objects have one owner. Reserve the cell before setting
            // its fields; release publishes them together via the key.
            if slot.key.compare_exchange(0, 1, Relaxed, Relaxed).is_ok() {
                slot.id.store(id, SeqCst);
                slot.value.store(value, Relaxed);
                slot.dred_number.store(dred_number, Relaxed);
                slot.recording.initialize(value);
                slot.key.store(key, SeqCst);
                return Some(Lease(slot));
            }
        }
        None
    }

    fn find(&'static self, key: usize) -> Option<&'static Slot> {
        // Callers hold the D3D object alive and its diagnostic owner lives
        // through the API call. A missing lease is reported as Unknown.
        self.candidates(key).find(|slot| slot.key.load(Acquire) == key)
    }
}

struct Lease(&'static Slot);

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.key.store(0, SeqCst);
    }
}

static LISTS: Table<8192> = Table::new();
static FENCES: Table<256> = Table::new();
const OPEN: u64 = 1;

/// RUN83 诊断：跨 CommandList 连续写同一资源的计数（**仅诊断**）。
///
/// 资源身份用 `Arc::as_ptr`，但**只在其 Arc 存活期间有效**：
/// 记录里同时保存 `Weak<Shadow>`；每次访问先 `upgrade()`，
/// 失败即说明原对象已释放，立即清理该记录——**避免把裸指针当永久 ID**。
/// **不额外增强引用**（`Weak` 不延长生产资源生命周期）。
pub(crate) mod cross_list {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, Weak};

    use crate::shadow::Shadow;

    struct Record {
        weak: Weak<Shadow>,
        list_id: u64,
        generation: u64,
        queue: u32,
    }

    struct State {
        last: Mutex<HashMap<usize, Record>>,
        total: AtomicU64,
        hits_same_list: AtomicU64,
        hits_same_queue: AtomicU64,
        hits_diff_queue: AtomicU64,
        reborn: AtomicU64,
        resources: AtomicU64,
        expired_cleaned: AtomicU64,
    }

    static STATE: OnceLock<State> = OnceLock::new();

    fn state() -> &'static State {
        STATE.get_or_init(|| State {
            last: Mutex::new(HashMap::new()),
            total: AtomicU64::new(0),
            hits_same_list: AtomicU64::new(0),
            hits_same_queue: AtomicU64::new(0),
            hits_diff_queue: AtomicU64::new(0),
            reborn: AtomicU64::new(0),
            resources: AtomicU64::new(0),
            expired_cleaned: AtomicU64::new(0),
        })
    }

    /// 记录一次"本 list 写入资源 X"。`weak` 用于生命周期验证。
    pub(crate) fn note_write(shadow: &std::sync::Arc<Shadow>, list: (u64, u64), queue: u32) {
        let st = state();
        st.total.fetch_add(1, Ordering::Relaxed);
        let key = Arc::as_ptr(shadow) as usize;
        let mut map = st.last.lock().unwrap_or_else(|e| e.into_inner());
        // 生命周期验证：原对象已释放 → 清理（防止地址复用误关联）
        if let Some(rec) = map.get(&key) {
            if rec.weak.upgrade().is_none() {
                map.remove(&key);
                st.expired_cleaned.fetch_add(1, Ordering::Relaxed);
                st.reborn.fetch_add(1, Ordering::Relaxed);
            }
        }
        match map.get(&key) {
            Some(rec) if rec.list_id == list.0 && rec.generation == list.1 => {
                st.hits_same_list.fetch_add(1, Ordering::Relaxed);      // 同一 List
            }
            Some(rec) if rec.queue == queue => {
                st.hits_same_queue.fetch_add(1, Ordering::Relaxed);     // 同 Queue 跨 List
            }
            Some(_) => {
                st.hits_diff_queue.fetch_add(1, Ordering::Relaxed);     // 异 Queue 跨 List
            }
            None => {
                st.resources.fetch_add(1, Ordering::Relaxed);
            }
        }
        map.insert(key, Record { weak: Arc::downgrade(shadow), list_id: list.0, generation: list.1, queue });
    }

    /// 聚合输出（每帧率行一次；**区间值**——读数后清零，与其它诊断行一致）。
    pub(crate) fn summary() -> Option<String> {
        let st = state();
        let t = st.total.swap(0, Ordering::Relaxed);
        Some(format!(
            "cross-list: total={} same_list={} same_queue={} diff_queue={} resources={} reborn={} expired_cleaned={}",
            t,
            st.hits_same_list.swap(0, Ordering::Relaxed),
            st.hits_same_queue.swap(0, Ordering::Relaxed),
            st.hits_diff_queue.swap(0, Ordering::Relaxed),
            st.resources.swap(0, Ordering::Relaxed),
            st.reborn.swap(0, Ordering::Relaxed),
            st.expired_cleaned.swap(0, Ordering::Relaxed),
        ))
    }

    /// 测试辅助：重置。
    #[cfg(test)]
    pub(crate) fn reset_for_tests() {
        let st = state();
        {
            st.last.lock().unwrap_or_else(|e| e.into_inner()).clear();
            for a in [&st.total, &st.hits_same_list, &st.hits_same_queue, &st.hits_diff_queue, &st.resources, &st.reborn, &st.expired_cleaned] {
                a.store(0, Ordering::Relaxed);
            }
        }
    }
}

pub(crate) struct ListTrace(Option<Lease>);

fn list_object(slot: &Slot, value: u64) -> Option<EventObject> {
    Some(EventObject::CommandList(CommandListRecording {
        id: CommandListId::from_raw(slot.id.load(Relaxed))?,
        generation: RecordingGeneration::from_raw(value >> 2)?,
    }))
}

impl ListTrace {
    /// RUN83 诊断：列表的稳定身份（id + 单调 generation）。
    /// **仅用于诊断关联**，不参与任何资源状态判断或 Barrier 决策。
    pub(crate) fn identity(&self) -> Option<(u64, u64)> {
        let lease = self.0.as_ref()?;
        let slot = lease.0;
        let id = slot.id.load(std::sync::atomic::Ordering::Relaxed);
        // `value` 的高位是 generation（见 `list_object`：value >> 2）。
        let value = slot.value.load(std::sync::atomic::Ordering::Relaxed);
        let generation = value >> 2;   // 与 `list_object` 相同：高位即 generation
        Some((id, generation))
    }

    pub(crate) fn new(list: &ID3D12GraphicsCommandList) -> Self {
        Self::with_dred_number(list, None)
    }

    pub(crate) fn with_dred_number(list: &ID3D12GraphicsCommandList, number: Option<u32>) -> Self {
        let created = || {
            journal()?;
            let identity = CommandListIdentity::allocate()?.recording();
            let key = list.as_raw() as usize;
            let label = number.map_or(0, |number| u64::from(number) + 1);
            let lease = LISTS.insert(key, identity.id.get(), (identity.generation.get() << 2) | OPEN, label);
            publish(DirectKind::CommandListCreated, Some(EventObject::CommandList(identity)), None,
                [DIRECT, u64::from(lease.is_some()), label]);
            lease
        };
        Self(created())
    }
}

pub(crate) struct ListChange {
    slot: &'static Slot,
    transition: Transition,
}

pub(crate) fn list_change(list: &ID3D12GraphicsCommandList) -> Option<ListChange> {
    journal()?;
    let slot = LISTS.find(list.as_raw() as usize)?;
    // Reset/Close callers hold the owning HostList or Prelude for the
    // duration of the API. The lease cannot be reused until that owner drops.
    let transition = slot.recording.begin()?;
    Some(ListChange { slot, transition })
}

impl ListChange {
    pub(crate) fn reset_begin(&self) -> Option<EventId> {
        publish(DirectKind::ResetBegin, list_object(self.slot, self.transition.old), None, [0; 3])
    }

    pub(crate) fn reset_end(self, begin: Option<EventId>, result: &WindowsResult<()>) {
        let (value, advanced) = super::direct::reset_state(self.transition.old, result.is_ok());
        let label = if advanced { self.slot.dred_number.load(Relaxed) } else { 0 };
        let marker = publish(DirectKind::ResetEnd, list_object(self.slot, value), begin, [status(result), u64::from(advanced), label]);
        if result.is_ok() && !advanced {
            self.slot.recording.invalidate();
        } else {
            // A failed native Reset leaves the diagnostic generation
            // unchanged, but proves no new usable lifecycle boundary.
            self.slot.recording.finish(self.transition, value, marker.filter(|_| advanced));
        }
    }

    pub(crate) fn closed(self, result: &WindowsResult<()>) {
        let value = super::direct::close_state(self.transition.old, result.is_ok());
        let label = if result.is_ok() { self.slot.dred_number.load(Relaxed) } else { 0 };
        let marker = publish(DirectKind::Closed, list_object(self.slot, value), None, [status(result), 0, label]);
        self.slot.recording.finish(self.transition, value, marker);
    }
}

impl Drop for ListTrace {
    fn drop(&mut self) {
        if let Some(Lease(slot)) = &self.0 {
            let object = CommandListId::from_raw(slot.id.load(Relaxed))
                .and_then(|id| slot.recording.observe(id))
                .map(|sample| EventObject::CommandList(sample.recording));
            // Unpublish the live lookup before the host drops its COM field.
            self.0 = None;
            publish(DirectKind::CommandListReleased, object, None, [0; 3]);
        }
    }
}

pub(crate) struct FenceTrace(Option<Lease>);

impl FenceTrace {
    pub(crate) fn new(fence: &ID3D12Fence) -> Self {
        let create = || {
            journal()?;
            let id = FenceId::allocate()?;
            let lease = FENCES.insert(fence.as_raw() as usize, id.get(), 0, 0);
            publish(DirectKind::FenceCreated, Some(EventObject::Fence(id)), None,
                [0, u64::from(lease.is_some()), 0]);
            lease
        };
        Self(create())
    }
}

impl Drop for FenceTrace {
    fn drop(&mut self) {
        self.0 = None;
    }
}

fn fence_slot(fence: &ID3D12Fence) -> Option<&'static Slot> {
    journal()?;
    FENCES.find(fence.as_raw() as usize)
}

fn fence_object(slot: &Slot) -> Option<EventObject> {
    Some(EventObject::Fence(FenceId::from_raw(slot.id.load(Relaxed))?))
}

fn status(result: &WindowsResult<()>) -> u64 {
    result.as_ref().err().map_or(0, |e| u64::from(e.code().0 as u32))
}

fn record_members(kind: DirectKind, batch: ExecuteBatchId, lists: &[Option<ID3D12CommandList>]) {
    for (index, list) in lists.iter().enumerate() {
        let sample = list.as_ref().and_then(|list| {
            let key = list.as_raw() as usize;
            let slot = LISTS.find(key)?;
            observe_bound(&slot.recording, &slot.key, &slot.id, key)
        });
        publish(kind, sample.map(|s| EventObject::CommandList(s.recording)),
            sample.and_then(|s| s.lifecycle), [batch.get(), index as u64, sample.map_or(0, |s| s.state)]);
    }
}

pub(crate) struct QueueTrace(Option<QueueId>);

impl QueueTrace {
    pub(crate) fn bind_main(&self, queue: &ID3D12CommandQueue) {
        if let Some(id) = self.0 {
            let _ = MAIN_QUEUE.set((queue.as_raw() as usize, id));
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.0.is_some()
    }

    pub(crate) fn main() -> Self {
        // opt-in and allocation happen once, at Host creation
        let journal = JOURNAL.get_or_init(|| {
            if !crate::asked_for!("VICTORY_DIRECT_JOURNAL") {
                return None;
            }
            match Journal::new_rolling(LANES, SLOTS) {
                Ok(journal) => Some(journal),
                Err(error) => {
                    tracing::warn!(?error, "could not allocate DIRECT journal");
                    None
                }
            }
        });
        let queue = journal.as_ref().and_then(|_| QueueId::allocate());
        if let Some(queue) = queue {
            publish(DirectKind::QueueCreated, Some(EventObject::Queue(queue)), None, [DIRECT, 0, 0]);
        }
        Self(queue)
    }

    pub(crate) fn execute_begin(
        &self, lists: &[Option<ID3D12CommandList>], source: u64, prior: Option<EventId>,
    ) -> Option<(ExecuteBatchId, Option<EventId>)> {
        let queue = self.0?;
        let batch = ExecuteBatchId::allocate()?;
        record_members(DirectKind::ExecuteMember, batch, lists);
        let begin = publish(DirectKind::ExecuteBegin, Some(EventObject::Queue(queue)), prior,
            [batch.get(), lists.len() as u64, source]);
        Some((batch, begin))
    }

    pub(crate) fn execute_return(
        &self, batch: Option<(ExecuteBatchId, Option<EventId>)>, lists: &[Option<ID3D12CommandList>],
    ) -> (Option<ExecuteBatchId>, Option<EventId>) {
        let Some((batch, begin)) = batch else { return (None, None) };
        let returned = publish(DirectKind::ExecuteReturn, self.0.map(EventObject::Queue), begin, [batch.get(), super::direct::VERIFIED_MEMBERS, 0]);
        record_members(DirectKind::ExecuteMemberEnd, batch, lists);
        (Some(batch), returned)
    }

    pub(crate) fn signal_begin(
        &self, fence: &ID3D12Fence, value: u64, batch: Option<ExecuteBatchId>, returned: Option<EventId>,
    ) -> Option<EventId> {
        let queue = self.0?;
        publish(DirectKind::SignalBegin, fence_slot(fence).and_then(fence_object), returned,
            [queue.get(), value, batch.map_or(NO_VALUE, ExecuteBatchId::get)])
    }

    pub(crate) fn signal_end(
        &self, fence: &ID3D12Fence, value: u64, begin: Option<EventId>, result: &WindowsResult<()>,
    ) -> Option<EventId> {
        let queue = self.0?;
        publish(DirectKind::SignalEnd, fence_slot(fence).and_then(fence_object), begin,
            [queue.get(), value, status(result)])
    }

    pub(crate) fn removed(&self, hr: u32) {
        let Some(journal) = journal() else { return };
        // On Windows a first access to Producer TLS may register a destructor
        // and allocate. Store the first HRESULT independently of that TLS and
        // of channel capacity. Even losing this CAS must still freeze.
        let _ = FIRST_REMOVAL.compare_exchange(0, REMOVAL_REPORTED | u64::from(hr), Release, Relaxed);
        journal.freeze();
    }
}

impl Drop for QueueTrace {
    fn drop(&mut self) {
        if let Some(queue) = self.0 {
            publish(DirectKind::QueueDestroyed, Some(EventObject::Queue(queue)), None, [DIRECT, 0, 0]);
        }
    }
}

pub(crate) fn wait_begin(fence: &ID3D12Fence, value: u64, signal: Option<EventId>) -> Option<EventId> {
    let slot = fence_slot(fence)?;
    publish(DirectKind::WaitBegin, fence_object(slot), signal, [value, super::fence::WAIT_WITH_RECEIPT, 0])
}

pub(crate) fn wait_end(fence: &ID3D12Fence, value: u64, begin: Option<EventId>, outcome: WaitOutcome, detail: u32) {
    if let Some(slot) = fence_slot(fence) {
        publish(DirectKind::WaitEnd, fence_object(slot), begin, [value, outcome as u64, u64::from(detail)]);
    }
}

pub(crate) struct CompletionCall {
    slot: &'static Slot,
    object: Option<EventObject>,
    begin: Option<EventId>,
    source: Observation,
}

pub(crate) fn completion_begin(fence: &ID3D12Fence, source: Observation, wait: Option<EventId>) -> Option<CompletionCall> {
    let slot = fence_slot(fence)?;
    let object = fence_object(slot);
    let begin = publish(DirectKind::CompletionQuery, object, wait, [source as u64, 0, 0]);
    Some(CompletionCall { slot, object, begin, source })
}

pub(crate) fn completion_end(call: Option<CompletionCall>, completed: u64) {
    if let Some(call) = call {
        // The removal sentinel must never poison the numeric high watermark.
        let flags = super::direct::observe_watermark(&call.slot.value, completed);
        publish(DirectKind::CompletionResult, call.object, call.begin, [completed, flags, call.source as u64]);
    }
}

pub(crate) struct QueueWaitCall {
    object: Option<EventObject>,
    queue: QueueId,
    begin: Option<EventId>,
}

pub(crate) fn queue_wait_begin(
    queue: &ID3D12CommandQueue, fence: &ID3D12Fence, value: u64, source: QueueWaitSource,
) -> Option<QueueWaitCall> {
    let &(key, queue_id) = MAIN_QUEUE.get()?;
    if queue.as_raw() as usize != key { return None; }
    let object = fence_slot(fence).and_then(fence_object);
    // No current DIRECT queue-wait site has a captured Signal receipt.
    let begin = publish(DirectKind::QueueWaitBegin, object, None, [queue_id.get(), value, source as u64]);
    Some(QueueWaitCall { object, queue: queue_id, begin })
}

pub(crate) fn queue_wait_end(call: Option<QueueWaitCall>, value: u64, result: &WindowsResult<()>) {
    if let Some(call) = call {
        publish(DirectKind::QueueWaitEnd, call.object, call.begin, [call.queue.get(), value, status(result)]);
    }
}

#[cfg(test)]
pub(crate) fn removal_test_journal() -> Option<&'static Journal> {
    journal()
}

#[cfg(test)]
pub(crate) fn fill_removal_test_channel() {
    producer_tls::try_with(|slot| {
        let mut slot = slot.borrow_mut();
        let producer = slot.as_mut().unwrap();
        for _ in 1..SLOTS {
            producer.record(super::EventKind::OBJECT_CREATED, None, None).unwrap();
        }
    }).unwrap();
}

#[cfg(test)]
pub(crate) fn take_removal_test_producer() -> Producer {
    producer_tls::try_with(|slot| slot.borrow_mut().take().unwrap()).unwrap()
}

#[cfg(test)]
pub(crate) fn removal_test_producer_tls_accessed() -> bool {
    producer_tls::ACCESSED.get()
}

#[cfg(test)]
pub(crate) mod removal_guard {
    use std::cell::Cell;

    thread_local! { pub(crate) static ACTIVE: Cell<bool> = const { Cell::new(false) }; }

    pub(crate) fn assert_outside(operation: &str) {
        ACTIVE.with(|active| assert!(!active.get(), "{operation} inside device removal"));
    }
}

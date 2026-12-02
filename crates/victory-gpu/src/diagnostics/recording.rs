//! Observes the list's recording state without extending the COM lifetime.
//! An odd revision brackets the native Reset/Close and its diagnostic event.
//! Sequentially consistent reads bracket the two data words.

use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

use super::{CommandListId, CommandListRecording, EventId, RecordingGeneration};

pub(super) struct RecordingState {
    revision: AtomicU64,
    packed: AtomicU64,
    marker: AtomicU64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RecordingSample {
    pub recording: CommandListRecording,
    pub state: u64,
    pub lifecycle: Option<EventId>,
}

pub(super) struct Transition {
    revision: u64,
    pub old: u64,
}

impl RecordingState {
    pub const fn empty() -> Self {
        Self { revision: AtomicU64::new(0), packed: AtomicU64::new(0), marker: AtomicU64::new(0) }
    }

    /// The slot's lifetime owner has exclusive access during binding.
    pub fn initialize(&self, value: u64) {
        self.packed.store(value, SeqCst);
        self.marker.store(0, SeqCst);
        self.revision.store(0, SeqCst);
    }

    pub fn begin(&self) -> Option<Transition> {
        let revision = self.revision.load(SeqCst);
        if revision == u64::MAX {
            return None;
        }
        // A simultaneous mutation, which D3D12 does not permit on one
        // command list, invalidates the diagnostic state for this lease.
        let next = if revision & 1 != 0 { u64::MAX } else { revision + 1 };
        if self.revision.compare_exchange(revision, next, SeqCst, SeqCst).is_err() {
            self.invalidate();
            return None;
        }
        (next != u64::MAX).then(|| Transition { revision: next, old: self.packed.load(SeqCst) })
    }

    pub fn finish(&self, transition: Transition, value: u64, marker: Option<EventId>) {
        if self.revision.load(SeqCst) != transition.revision {
            return;
        }
        self.packed.store(value, SeqCst);
        self.marker.store(marker.map_or(0, EventId::get), SeqCst);
        let _ = self.revision.compare_exchange(transition.revision, transition.revision + 1, SeqCst, SeqCst);
    }

    pub fn invalidate(&self) {
        self.revision.store(u64::MAX, SeqCst);
    }

    pub fn observe(&self, id: CommandListId) -> Option<RecordingSample> {
        let revision = self.revision.load(SeqCst);
        if revision & 1 != 0 {
            return None;
        }
        let packed = self.packed.load(SeqCst);
        let lifecycle = EventId::from_raw(self.marker.load(SeqCst));
        if self.revision.load(SeqCst) != revision {
            return None;
        }
        Some(RecordingSample {
            recording: CommandListRecording { id, generation: RecordingGeneration::from_raw(packed >> 2)? },
            state: packed & 3,
            lifecycle,
        })
    }
}

/// Validate a sampled table binding on both sides of the observation.
/// Native addresses stay in the live registry and never enter the wire.
pub(super) fn observe_bound(
    state: &RecordingState,
    key: &std::sync::atomic::AtomicUsize,
    identity: &AtomicU64,
    expected_key: usize,
) -> Option<RecordingSample> {
    if key.load(SeqCst) != expected_key {
        return None;
    }
    let id = CommandListId::from_raw(identity.load(SeqCst))?;
    let sample = state.observe(id)?;
    (key.load(SeqCst) == expected_key && identity.load(SeqCst) == id.get()).then_some(sample)
}

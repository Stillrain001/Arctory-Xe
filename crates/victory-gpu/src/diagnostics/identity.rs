//! Process-local diagnostic identities. Native handles and addresses can
//! accompany these identities as observations, but never determine them.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

static OBJECTS: AtomicU64 = AtomicU64::new(0);
static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static EVENTS: AtomicU64 = AtomicU64::new(0);

fn issue(counter: &AtomicU64) -> Option<NonZeroU64> {
    let previous = counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |last| last.checked_add(1))
        .ok()?;
    // A successful update already checked this addition.
    NonZeroU64::new(previous + 1)
}

macro_rules! identity {
    ($($name:ident),+ $(,)?) => {
        $(
            #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
            #[repr(transparent)]
            pub struct $name(NonZeroU64);

            impl $name {
                pub const fn get(self) -> u64 {
                    self.0.get()
                }

                pub(super) const fn from_raw(value: u64) -> Option<Self> {
                    match NonZeroU64::new(value) {
                        Some(value) => Some(Self(value)),
                        None => None,
                    }
                }
            }
        )+
    };
}

identity!(
    ResourceId, CommandListId, QueueId, DescriptorHeapId, FenceId, ThreadInstanceId,
    EventId, ExecuteBatchId, AllocationGeneration, RecordingGeneration,
);

macro_rules! object_ids {
    ($($name:ident),+ $(,)?) => {
        $(
            impl $name {
                /// Issues an identity for a new object or thread instance.
                pub fn allocate() -> Option<Self> {
                    issue(&OBJECTS).map(Self)
                }
            }
        )+
    };
}

object_ids!(QueueId, DescriptorHeapId, FenceId, ThreadInstanceId, ExecuteBatchId);

impl EventId {
    pub(super) fn allocate() -> Option<Self> {
        issue(&EVENTS).map(Self)
    }
}

/// A snapshot of the resource and the backing allocation it used.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ResourceAllocation {
    pub id: ResourceId,
    pub generation: AllocationGeneration,
}

/// Held by the diagnostic owner for one resource object.
#[derive(Debug)]
pub struct ResourceIdentity {
    current: ResourceAllocation,
}

impl ResourceIdentity {
    /// Issues a new object and allocation identity. Use this for a new
    /// resource even when its address or native handle was used before.
    pub fn allocate() -> Option<Self> {
        Some(Self {
            current: ResourceAllocation {
                id: ResourceId(issue(&OBJECTS)?),
                generation: AllocationGeneration(issue(&ALLOCATIONS)?),
            },
        })
    }

    pub const fn allocation(&self) -> ResourceAllocation {
        self.current
    }

    /// Records replacement of the backing for the same resource object.
    /// Call after replacement succeeded. The old snapshot stays valid as
    /// the identity of the former allocation.
    pub fn replace_allocation(&mut self) -> Option<ResourceAllocation> {
        self.current.generation = AllocationGeneration(issue(&ALLOCATIONS)?);
        Some(self.current)
    }
}

/// The identity of one recording, which can be submitted multiple times.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CommandListRecording {
    pub id: CommandListId,
    pub generation: RecordingGeneration,
}

/// Held by the diagnostic owner for one command list object.
#[derive(Debug)]
pub struct CommandListIdentity {
    current: CommandListRecording,
}

impl CommandListIdentity {
    pub fn allocate() -> Option<Self> {
        Some(Self {
            current: CommandListRecording {
                id: CommandListId(issue(&OBJECTS)?),
                generation: RecordingGeneration(NonZeroU64::MIN),
            },
        })
    }

    pub const fn recording(&self) -> CommandListRecording {
        self.current
    }

    /// Call after a successful Reset. Closing or submitting a recording
    /// leaves its generation unchanged. Exhaustion leaves the value intact.
    pub fn advance_recording(&mut self) -> Option<CommandListRecording> {
        let next = self.current.generation.get().checked_add(1)?;
        self.current.generation = RecordingGeneration::from_raw(next)?;
        Some(self.current)
    }
}

#[cfg(test)]
mod exhaustion {
    use super::*;

    #[test]
    fn counters_stop_when_the_last_nonzero_id_has_been_issued() {
        let counter = AtomicU64::new(u64::MAX - 1);
        assert_eq!(issue(&counter).map(NonZeroU64::get), Some(u64::MAX));
        assert_eq!(issue(&counter), None);
        assert_eq!(issue(&counter), None);
    }

    #[test]
    fn reset_generation_cannot_wrap() {
        let mut list = CommandListIdentity::allocate().unwrap();
        list.current.generation = RecordingGeneration::from_raw(u64::MAX).unwrap();
        let last = list.recording();
        assert_eq!(list.advance_recording(), None);
        assert_eq!(list.recording(), last);
    }
}

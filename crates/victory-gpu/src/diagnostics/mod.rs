//! Value types for diagnostics recorded beside the host API. This module
//! has no recorder and allocates no identities until a caller asks for one.

mod clock;
mod event;
mod identity;
mod journal;
mod snapshot;

pub use clock::{ClockSource, TimeUnit, Timestamp};
pub use event::{DiagnosticEvent, EventDecodeError, EventKind, EventObject};
pub use identity::{
    AllocationGeneration, CommandListId, CommandListIdentity, CommandListRecording, DescriptorHeapId,
    EventId, FenceId, QueueId, RecordingGeneration, ResourceAllocation, ResourceId, ResourceIdentity,
    ThreadInstanceId,
};

pub use journal::{Journal, JournalConfigError, Producer, PublishError, RegisterError};
pub use snapshot::{JournalSnapshot, SnapshotDecodeError, ThreadInfo, ThreadSnapshot};

#[cfg(test)]
mod tests;

//! Value types for diagnostics recorded beside the host API. This module
//! has no recorder and allocates no identities until a caller asks for one.

mod clock;
mod event;
mod identity;
mod journal;
mod direct;
mod fence;
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) mod direct_host;
#[cfg(any(test, windows))]
mod recording;
mod snapshot;

#[cfg(windows)]
pub use clock::{session, qpc_frequency};
#[cfg(windows)]
pub(crate) use clock::qpc;
pub use clock::{ClockSource, TimeUnit, Timestamp};
pub use event::{DiagnosticEvent, EventDecodeError, EventKind, EventObject};
pub use identity::{
    AllocationGeneration, CommandListId, CommandListIdentity, CommandListRecording, DescriptorHeapId,
    EventId, ExecuteBatchId, FenceId, QueueId, RecordingGeneration, ResourceAllocation, ResourceId, ResourceIdentity,
    ThreadInstanceId,
};

pub use journal::{CheckpointError, Journal, JournalConfigError, Producer, PublishError, RegisterError, RollingStats};
pub use snapshot::{JournalSnapshot, SnapshotDecodeError, ThreadInfo, ThreadSnapshot};

pub use fence::{FenceEvidence, FenceOperation, FenceOperationKind, FenceResult, FenceTimeline, QueueWaitSource, SignalDependency, WaitObservation};

pub use direct::{Batch, BatchMember, DirectTimeline, DirectKind, MemberEvidence, Observation, RecordingHistory, SignalEvidence, WaitOutcome};
#[cfg(all(windows, feature = "diagnostics"))]
pub use direct_host::{
    DirectCheckpoint, RemovalObservation, direct_device_removed_hresult, direct_rolling_stats,
    drain_direct_queue, freeze_direct_queue, snapshot_direct_queue, try_direct_checkpoint,
};

#[cfg(test)]
mod tests;

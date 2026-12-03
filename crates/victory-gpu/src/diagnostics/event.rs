//! The fixed-width v1 event envelope. Numeric kinds can be added without
//! changing the envelope. A separate session header and payload transport
//! can later use the event ID to associate these values with other data.

use std::num::NonZeroU16;

use super::{
    AllocationGeneration, ClockSource, CommandListId, CommandListRecording, DescriptorHeapId,
    EventId, FenceId, QueueId, RecordingGeneration, ResourceAllocation, ResourceId,
    ThreadInstanceId, TimeUnit, Timestamp,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(transparent)]
pub struct EventKind(NonZeroU16);

impl EventKind {
    pub const OBJECT_CREATED: Self = Self(NonZeroU16::MIN);
    pub const OBJECT_RELEASED: Self = Self(NonZeroU16::new(2).unwrap());
    pub const COMMAND_LIST_RESET: Self = Self(NonZeroU16::new(3).unwrap());

    /// Keeps an unfamiliar kind intact for readers of the same envelope.
    pub const fn from_code(code: u16) -> Option<Self> {
        match NonZeroU16::new(code) {
            Some(code) => Some(Self(code)),
            None => None,
        }
    }

    pub const fn code(self) -> u16 {
        self.0.get()
    }
}

/// The subject of an event. Only resources and recordings have generations
/// in v1. The remaining objects get a fresh ID for each lifetime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventObject {
    Resource(ResourceAllocation),
    CommandList(CommandListRecording),
    Queue(QueueId),
    DescriptorHeap(DescriptorHeapId),
    Fence(FenceId),
    Thread(ThreadInstanceId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiagnosticEvent {
    id: EventId,
    pub kind: EventKind,
    pub timestamp: Timestamp,
    pub thread: ThreadInstanceId,
    pub object: Option<EventObject>,
    pub related: Option<EventId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventDecodeError {
    WrongSize,
    UnsupportedVersion(u16),
    InvalidKind,
    UnknownClockSource(u8),
    UnknownTimeUnit(u8),
    InvalidClockUnit,
    NonzeroReservedByte,
    InvalidEventId,
    InvalidThreadId,
    UnknownObjectTag(u8),
    InvalidObject,
}

impl DiagnosticEvent {
    pub const VERSION: u16 = 1;
    pub const WIRE_SIZE: usize = 56;

    /// Issues a new event ID. It identifies this record and does not imply
    /// CPU or GPU execution order.
    pub fn new(
        kind: EventKind,
        timestamp: Timestamp,
        thread: ThreadInstanceId,
        object: Option<EventObject>,
        related: Option<EventId>,
    ) -> Option<Self> {
        Some(Self { id: EventId::allocate()?, kind, timestamp, thread, object, related })
    }

    pub const fn id(&self) -> EventId {
        self.id
    }

    pub const fn version(&self) -> u16 {
        Self::VERSION
    }

    /// The header is version (u16), kind (u16), source, unit, subject tag
    /// and reserved byte. The remaining fields are six little-endian u64s:
    /// event, ticks, thread, subject, generation and related event.
    /// Zero denotes an absent subject, generation or related event.
    pub fn to_bytes(self) -> [u8; Self::WIRE_SIZE] {
        let (tag, object, generation) = match self.object {
            None => (0, 0, 0),
            Some(EventObject::Resource(r)) => (1, r.id.get(), r.generation.get()),
            Some(EventObject::CommandList(l)) => (2, l.id.get(), l.generation.get()),
            Some(EventObject::Queue(id)) => (3, id.get(), 0),
            Some(EventObject::DescriptorHeap(id)) => (4, id.get(), 0),
            Some(EventObject::Fence(id)) => (5, id.get(), 0),
            Some(EventObject::Thread(id)) => (6, id.get(), 0),
        };
        let mut out = [0; Self::WIRE_SIZE];
        out[..2].copy_from_slice(&self.version().to_le_bytes());
        out[2..4].copy_from_slice(&self.kind.code().to_le_bytes());
        out[4] = self.timestamp.source() as u8;
        out[5] = self.timestamp.unit() as u8;
        out[6] = tag;
        for (dst, value) in out[8..].chunks_exact_mut(8).zip([
            self.id.get(),
            self.timestamp.ticks(),
            self.thread.get(),
            object,
            generation,
            self.related.map_or(0, EventId::get),
        ]) {
            dst.copy_from_slice(&value.to_le_bytes());
        }
        out
    }

    /// Reads a complete v1 envelope. This does not issue new local IDs.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, EventDecodeError> {
        use EventDecodeError::*;

        // Inspect the version first so a future envelope with a different
        // length is still reported as an unsupported version.
        let &[lo, hi, ..] = bytes else { return Err(WrongSize) };
        let version = u16::from_le_bytes([lo, hi]);
        if version != Self::VERSION {
            return Err(UnsupportedVersion(version));
        }
        if bytes.len() != Self::WIRE_SIZE {
            return Err(WrongSize);
        }
        let kind = EventKind::from_code(u16::from_le_bytes([bytes[2], bytes[3]])).ok_or(InvalidKind)?;
        let source = match bytes[4] {
            1 => ClockSource::ProcessInstant,
            2 => ClockSource::Qpc,
            other => return Err(UnknownClockSource(other)),
        };
        let unit = match bytes[5] {
            1 => TimeUnit::Nanoseconds,
            2 => TimeUnit::CounterTicks,
            other => return Err(UnknownTimeUnit(other)),
        };
        if (source == ClockSource::Qpc) != (unit == TimeUnit::CounterTicks) {
            return Err(InvalidClockUnit);
        }
        if bytes[7] != 0 {
            return Err(NonzeroReservedByte);
        }
        let id = EventId::from_raw(word(bytes, 8)).ok_or(InvalidEventId)?;
        let timestamp = Timestamp::from_parts(word(bytes, 16), source, unit);
        let thread = ThreadInstanceId::from_raw(word(bytes, 24)).ok_or(InvalidThreadId)?;
        let object = decode_object(bytes[6], word(bytes, 32), word(bytes, 40))?;
        let related = EventId::from_raw(word(bytes, 48));
        Ok(Self { id, kind, timestamp, thread, object, related })
    }
}

fn word(bytes: &[u8], offset: usize) -> u64 {
    let mut result = [0; 8];
    result.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_le_bytes(result)
}

fn decode_object(tag: u8, id: u64, generation: u64) -> Result<Option<EventObject>, EventDecodeError> {
    use EventDecodeError::*;

    let object = match tag {
        0 if id == 0 && generation == 0 => return Ok(None),
        1 => EventObject::Resource(ResourceAllocation {
            id: ResourceId::from_raw(id).ok_or(InvalidObject)?,
            generation: AllocationGeneration::from_raw(generation).ok_or(InvalidObject)?,
        }),
        2 => EventObject::CommandList(CommandListRecording {
            id: CommandListId::from_raw(id).ok_or(InvalidObject)?,
            generation: RecordingGeneration::from_raw(generation).ok_or(InvalidObject)?,
        }),
        3 if generation == 0 => EventObject::Queue(QueueId::from_raw(id).ok_or(InvalidObject)?),
        4 if generation == 0 => EventObject::DescriptorHeap(DescriptorHeapId::from_raw(id).ok_or(InvalidObject)?),
        5 if generation == 0 => EventObject::Fence(FenceId::from_raw(id).ok_or(InvalidObject)?),
        6 if generation == 0 => EventObject::Thread(ThreadInstanceId::from_raw(id).ok_or(InvalidObject)?),
        0 | 3..=6 => return Err(InvalidObject),
        other => return Err(UnknownObjectTag(other)),
    };
    Ok(Some(object))
}

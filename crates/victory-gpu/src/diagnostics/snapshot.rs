//! Owned snapshots of unread events. Encoding and decoding are cold-path
//! operations and do not acquire live collector state.

use std::collections::BTreeSet;
use std::io::{self, Write};

use super::{DiagnosticEvent, EventDecodeError, ThreadInstanceId};

const MAGIC: [u8; 8] = *b"VGJOURNL";
const V1: u16 = 1;
const V2: u16 = 2;
const PAYLOAD_SIZE: usize = 24;
const THREAD_HEADER: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ThreadInfo {
    pub id: ThreadInstanceId,
    pub os_tid: Option<u32>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct ThreadSnapshot {
    pub thread: ThreadInfo,
    pub exited: bool,
    pub dropped_full: u64,
    /// Freeze caught a reservation that will never appear in the FIFO.
    pub incomplete_at_freeze: bool,
    /// Unread, committed events in this producer's publication order.
    pub events: Vec<DiagnosticEvent>,
    pub(super) payloads: Vec<[u64; 3]>,
}

impl ThreadSnapshot {
    pub fn payload(&self, index: usize) -> Option<[u64; 3]> {
        self.events.get(index)?;
        Some(self.payloads.get(index).copied().unwrap_or_default())
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct JournalSnapshot {
    /// All channels had closed when this capture began.
    pub frozen: bool,
    /// Cumulative counts from previous draining calls. A thread reclaimed
    /// by the current drain still appears exclusively in the rows below.
    pub reclaimed_threads: u64,
    pub reclaimed_full_drops: u64,
    pub reclaimed_incomplete: u64,
    /// Registrations rejected because all channels were assigned.
    pub rejected_registrations: u64,
    pub unregistered_events: u64,
    /// Rows are in channel order. Neither this order nor event IDs specify
    /// cross-thread publication, execution or queue order.
    pub threads: Vec<ThreadSnapshot>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotDecodeError {
    InvalidHeader,
    UnsupportedVersion(u16),
    Truncated,
    InvalidThread,
    WrongEventThread,
    InvalidEventOrder,
    Event(EventDecodeError),
    TrailingBytes,
    AllocationFailed,
}

impl JournalSnapshot {
    /// Little-endian header, five u64s (four counters and thread count),
    /// then v2's unregistered-count word, 32-byte thread headers, and
    /// event records. V2 records append three words to the v1 envelope.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write_to(&mut out).expect("writes to a Vec cannot return an I/O error");
        out
    }

    /// Writes the existing v1/v2 format to a cold-path consumer.
    pub fn write_to(&self, mut out: impl Write) -> io::Result<()> {
        #[cfg(all(test, windows, feature = "diagnostics"))]
        super::direct_host::removal_guard::assert_outside("snapshot encoding");
        out.write_all(&MAGIC)?;
        let version = if self.unregistered_events != 0 || self.threads.iter().any(|row| row.payloads.iter().any(|p| *p != [0; 3])) { V2 } else { V1 };
        out.write_all(&version.to_le_bytes())?;
        out.write_all(&[u8::from(self.frozen), 0, 0, 0, 0, 0])?;
        for value in [
            self.reclaimed_threads,
            self.reclaimed_full_drops,
            self.reclaimed_incomplete,
            self.rejected_registrations,
            self.threads.len() as u64,
        ] {
            out.write_all(&value.to_le_bytes())?;
        }
        if version == V2 {
            out.write_all(&self.unregistered_events.to_le_bytes())?;
        }
        for row in &self.threads {
            out.write_all(&row.thread.id.get().to_le_bytes())?;
            out.write_all(&row.thread.os_tid.unwrap_or(0).to_le_bytes())?;
            let flags = u8::from(row.exited)
                | (u8::from(row.incomplete_at_freeze) << 1)
                | (u8::from(row.thread.os_tid.is_some()) << 2);
            out.write_all(&[flags, 0, 0, 0])?;
            out.write_all(&row.dropped_full.to_le_bytes())?;
            out.write_all(&(row.events.len() as u64).to_le_bytes())?;
            for (index, event) in row.events.iter().enumerate() {
                out.write_all(&event.to_bytes())?;
                if version == V2 {
                    for word in row.payload(index).unwrap_or_default() {
                        out.write_all(&word.to_le_bytes())?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SnapshotDecodeError> {
        use SnapshotDecodeError::*;

        let mut reader = Reader(bytes);
        if reader.take()? != MAGIC {
            return Err(InvalidHeader);
        }
        let version = u16::from_le_bytes(reader.take()?);
        if version != V1 && version != V2 {
            return Err(UnsupportedVersion(version));
        }
        let [frozen, reserved @ ..] = reader.take::<6>()?;
        if frozen > 1 || reserved != [0; 5] {
            return Err(InvalidHeader);
        }
        let reclaimed_threads = reader.word()?;
        let reclaimed_full_drops = reader.word()?;
        let reclaimed_incomplete = reader.word()?;
        let rejected_registrations = reader.word()?;
        let count = reader.count(THREAD_HEADER)?;
        let unregistered_events = if version == V2 { reader.word()? } else { 0 };
        let mut threads = Vec::new();
        threads.try_reserve_exact(count).map_err(|_| AllocationFailed)?;
        let mut seen = BTreeSet::new();
        for _ in 0..count {
            let id = ThreadInstanceId::from_raw(reader.word()?).ok_or(InvalidThread)?;
            let tid = u32::from_le_bytes(reader.take()?);
            let [flags, reserved @ ..] = reader.take::<4>()?;
            if flags & !7 != 0 || reserved != [0; 3] || (flags & 4 == 0 && tid != 0) || !seen.insert(id) {
                return Err(InvalidThread);
            }
            let dropped_full = reader.word()?;
            let width = DiagnosticEvent::WIRE_SIZE + if version == V2 { PAYLOAD_SIZE } else { 0 };
            let count = reader.count(width)?;
            let mut events = Vec::<DiagnosticEvent>::new();
            events.try_reserve_exact(count).map_err(|_| AllocationFailed)?;
            let mut payloads = Vec::new();
            payloads.try_reserve_exact(count).map_err(|_| AllocationFailed)?;
            for _ in 0..count {
                let raw = reader.take::<{ DiagnosticEvent::WIRE_SIZE }>()?;
                let event = DiagnosticEvent::from_bytes(&raw).map_err(Event)?;
                if event.thread != id {
                    return Err(WrongEventThread);
                }
                if events.last().is_some_and(|last| last.id() >= event.id()) {
                    return Err(InvalidEventOrder);
                }
                events.push(event);
                payloads.push(if version == V2 { [reader.word()?, reader.word()?, reader.word()?] } else { [0; 3] });
            }
            threads.push(ThreadSnapshot {
                thread: ThreadInfo { id, os_tid: (flags & 4 != 0).then_some(tid) },
                exited: flags & 1 != 0,
                incomplete_at_freeze: flags & 2 != 0,
                dropped_full,
                events,
                payloads,
            });
        }
        if !reader.0.is_empty() {
            return Err(TrailingBytes);
        }
        Ok(Self {
            frozen: frozen != 0,
            reclaimed_threads,
            reclaimed_full_drops,
            reclaimed_incomplete,
            rejected_registrations,
            unregistered_events,
            threads,
        })
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], SnapshotDecodeError> {
        let (part, rest) = self.0.split_first_chunk::<N>().ok_or(SnapshotDecodeError::Truncated)?;
        self.0 = rest;
        Ok(*part)
    }

    fn word(&mut self) -> Result<u64, SnapshotDecodeError> {
        Ok(u64::from_le_bytes(self.take()?))
    }

    fn count(&mut self, size: usize) -> Result<usize, SnapshotDecodeError> {
        let count = usize::try_from(self.word()?).map_err(|_| SnapshotDecodeError::Truncated)?;
        if count > self.0.len() / size {
            return Err(SnapshotDecodeError::Truncated);
        }
        Ok(count)
    }
}

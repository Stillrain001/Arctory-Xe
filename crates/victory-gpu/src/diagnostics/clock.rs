//! A monotonic clock shared by all threads in a process. Pair timestamps
//! with session metadata before comparing records from independent runs.

use std::sync::OnceLock;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ClockSource {
    /// Elapsed time since the process's first call to this clock.
    ProcessInstant = 1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum TimeUnit {
    Nanoseconds = 1,
}

/// A CPU timestamp with its clock source and unit. Equal readings are
/// allowed by the platform clock and do not impose an order on events.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timestamp {
    ticks: u64,
    source: ClockSource,
    unit: TimeUnit,
}

impl Timestamp {
    pub fn now() -> Self {
        static ORIGIN: OnceLock<Instant> = OnceLock::new();
        let elapsed = ORIGIN.get_or_init(Instant::now).elapsed();
        Self::from_parts(
            u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX),
            ClockSource::ProcessInstant,
            TimeUnit::Nanoseconds,
        )
    }

    pub const fn ticks(self) -> u64 {
        self.ticks
    }

    pub const fn source(self) -> ClockSource {
        self.source
    }

    pub const fn unit(self) -> TimeUnit {
        self.unit
    }

    pub(super) const fn from_parts(ticks: u64, source: ClockSource, unit: TimeUnit) -> Self {
        Self { ticks, source, unit }
    }
}

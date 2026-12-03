//! A monotonic clock shared by all threads in a process. Pair timestamps
//! with session metadata before comparing records from independent runs.

use std::sync::OnceLock;

#[cfg(windows)]
pub(crate) fn qpc() -> u64 {
    let mut ticks = 0;
    // SAFETY: the output is a writable i64. QPC is always available on supported Windows.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut ticks) };
    ticks as u64
}

#[cfg(windows)]
pub fn qpc_frequency() -> u64 {
    static FREQUENCY: OnceLock<u64> = OnceLock::new();
    *FREQUENCY.get_or_init(|| {
        let mut hz = 0;
        // SAFETY: the output is a writable i64.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut hz) };
        hz as u64
    })
}

/// Export-only metadata. A missing GUID disables cross-file association.
#[cfg(windows)]
pub struct Session {
    /// FILETIME sampled between the two raw QPC readings.
    pub clock_anchor: (u64, u64, u64),
    pub id: Option<String>,
    pub pid: u32,
    pub process_start_filetime: Option<u64>,
    pub executable: std::path::PathBuf,
}

#[cfg(windows)]
pub fn session() -> &'static Session {
    static SESSION: OnceLock<Session> = OnceLock::new();
    SESSION.get_or_init(|| {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let [mut start, mut end, mut kernel, mut user] = Default::default();
        // SAFETY: the pseudo handle is valid and all four outputs are writable.
        let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut start, &mut end, &mut kernel, &mut user) };
        let filetime = |t: windows_sys::Win32::Foundation::FILETIME| {
            (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
        };
        let mut utc = Default::default();
        let before = qpc();
        // SAFETY: the output is a writable FILETIME.
        unsafe { windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime(&mut utc) };
        let after = qpc();
        Session {
            clock_anchor: (before, filetime(utc), after),
            id: windows::core::GUID::new().ok().map(|id| format!("{id:?}")),
            pid: std::process::id(),
            process_start_filetime: (ok != 0).then(|| filetime(start)),
            executable: std::env::current_exe().unwrap_or_default(),
        }
    })
}

#[cfg(not(windows))]
use std::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ClockSource {
    /// Elapsed time since the process's first call to this clock.
    ProcessInstant = 1,
    Qpc = 2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum TimeUnit {
    Nanoseconds = 1,
    CounterTicks = 2,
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
    #[cfg(windows)]
    pub fn now() -> Self {
        Self::from_parts(qpc(), ClockSource::Qpc, TimeUnit::CounterTicks)
    }

    #[cfg(not(windows))]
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

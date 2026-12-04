//! Read-only system metrics for the snapshot worker. Each API has its own QPC bracket.

use crate::diagnostics::qpc;
use windows_sys::Win32::System::{
    ProcessStatus::{K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS_EX},
    Threading::GetCurrentProcess,
};

#[derive(Debug)]
pub struct Sample<T> {
    pub qpc: [u64; 2],
    pub value: Option<T>,
}

#[derive(Debug, Default)]
pub struct ProcessMemory {
    pub private_bytes: u64,
    pub working_set_bytes: u64,
}

#[derive(Debug, Default)]
pub struct SystemMemory {
    pub commit_bytes: u64,
    pub commit_limit_bytes: u64,
    pub physical_available_bytes: u64,
}

#[derive(Debug)]
pub struct Metrics {
    pub process: Sample<ProcessMemory>,
    pub system: Sample<SystemMemory>,
    /// Node 0, local and non-local. Each holds budget, usage, available, reserved.
    pub dxgi: Sample<[[u64; 4]; 2]>,
}

fn sample<T>(read: impl FnOnce() -> Option<T>) -> Sample<T> {
    let before = qpc();
    let value = read();
    Sample { qpc: [before, qpc()], value }
}

fn process() -> Option<ProcessMemory> {
    let mut count = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the pseudo-handle is live and the structure has the extended size.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut count).cast(), count.cb) };
    (ok != 0).then_some(ProcessMemory { private_bytes: count.PrivateUsage as u64, working_set_bytes: count.WorkingSetSize as u64 })
}

fn system() -> Option<SystemMemory> {
    let mut count = PERFORMANCE_INFORMATION { cb: size_of::<PERFORMANCE_INFORMATION>() as u32, ..Default::default() };
    // SAFETY: count is writable and sized for the API.
    if unsafe { K32GetPerformanceInfo(&mut count, count.cb) } == 0 {
        return None;
    }
    let page = count.PageSize as u64;
    Some(SystemMemory {
        commit_bytes: (count.CommitTotal as u64).checked_mul(page)?,
        commit_limit_bytes: (count.CommitLimit as u64).checked_mul(page)?,
        physical_available_bytes: (count.PhysicalAvailable as u64).checked_mul(page)?,
    })
}

pub fn sample_metrics() -> Metrics {
    Metrics {
        process: sample(process),
        system: sample(system),
        dxgi: sample(|| crate::host::made_host()?.video_memory_groups()),
    }
}


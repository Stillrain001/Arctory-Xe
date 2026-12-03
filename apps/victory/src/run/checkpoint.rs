//! Manual GPU Journal checkpoints on the CLI thread, while the title runs
//! on its own thread. The named event carries only an edge, so requests
//! can coalesce while an export is in progress.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use victory_hle::journal_diagnostics::{DirectCheckpoint, RemovalObservation, try_direct_checkpoint};
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, SetLastError, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForMultipleObjects};

const DIRECTORY_ENV: &str = "VICTORY_JOURNAL_CHECKPOINT_DIR";

pub(super) struct Checkpoints {
    event: OwnedHandle,
    root: PathBuf,
    run_id: String,
    pid: u32,
    binary: blake3::Hash,
    sequence: u64,
}

impl Checkpoints {
    pub(super) fn from_env() -> Option<Self> {
        let root = PathBuf::from(std::env::var_os(DIRECTORY_ENV)?);
        match Self::open(&root) {
            Ok(checkpoints) => Some(checkpoints),
            Err(error) => {
                note(format_args!("checkpoint setup failed: {error:#}"));
                None
            }
        }
    }

    fn open(root: &Path) -> Result<Self> {
        anyhow::ensure!(root.is_absolute(), "{DIRECTORY_ENV} requires an absolute path");
        victory_core::ensure_outside_repo(root)?;
        let pid = std::process::id();
        let run_id = format!("{pid}-{}", unix_nanos()?);
        let event_name = format!(r"Local\Victory-Journal-{run_id}");
        let event = named_event(&event_name).context("creating checkpoint event")?;

        let mut hasher = blake3::Hasher::new();
        let exe = std::env::current_exe()?;
        hasher.update_reader(File::open(&exe)?).context("hashing the running executable")?;

        fs::create_dir_all(root).with_context(|| format!("creating {}", root.display()))?;
        let root = fs::canonicalize(root)?.join(&run_id);
        fs::create_dir(&root).with_context(|| format!("creating {}", root.display()))?;
        note(format_args!("checkpoint event={event_name} directory={}", root.display()));
        Ok(Self { event, root, run_id, pid, binary: hasher.finalize(), sequence: 0 })
    }

    pub(super) fn serve_until_exit<T>(&mut self, title: &JoinHandle<T>) {
        loop {
            match wait_for_request(title.as_raw_handle(), &self.event, INFINITE) {
                Ok(Wake::TitleExited) => return,
                Ok(Wake::Checkpoint) => match self.export() {
                    Ok(path) => note(format_args!("checkpoint saved: {}", path.display())),
                    Err(error) => note(format_args!("checkpoint skipped: {error:#}")),
                },
                Ok(Wake::Unexpected(status)) => {
                    note(format_args!("checkpoint wait returned {status:#x}; returning to title join"));
                    return;
                }
                Err(error) => {
                    note(format_args!("checkpoint wait failed: {error}; returning to title join"));
                    return;
                }
            }
        }
    }

    fn export(&mut self) -> Result<PathBuf> {
        let requested_ns = unix_nanos()?;
        let checkpoint = try_direct_checkpoint().map_err(|error| anyhow::anyhow!("{error:?}"))?;
        self.sequence = self.sequence.checked_add(1).context("checkpoint IDs exhausted")?;
        let path = self.root.join(format!("checkpoint-{:06}", self.sequence));
        let metadata = Metadata {
            run_id: &self.run_id,
            pid: self.pid,
            binary: self.binary,
            sequence: self.sequence,
            requested_ns,
        };
        save_checkpoint(&path, &metadata, &checkpoint, new_file)
            .with_context(|| format!("exporting {}", path.display()))?;
        Ok(path)
    }
}

fn note(message: std::fmt::Arguments<'_>) {
    let _ = writeln!(io::stderr().lock(), "victory: {message}");
}

fn unix_nanos() -> Result<u128> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())
}

fn named_event(name: &str) -> io::Result<OwnedHandle> {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: the name is NUL-terminated. Default security and no inheritance;
    // the returned handle is owned by this process.
    let (handle, status) = unsafe {
        SetLastError(0);
        let handle = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
        (handle, GetLastError())
    };
    if handle.is_null() {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    // SAFETY: the successful call returned an owned event handle.
    let event = unsafe { OwnedHandle::from_raw_handle(handle) };
    if status == ERROR_ALREADY_EXISTS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(event)
}

#[derive(Debug, Eq, PartialEq)]
enum Wake {
    TitleExited,
    Checkpoint,
    Unexpected(u32),
}

fn wait_for_request(title: RawHandle, event: &OwnedHandle, millis: u32) -> io::Result<Wake> {
    // The title comes first so it wins when both handles are signalled.
    let handles = [title, event.as_raw_handle()];
    // SAFETY: both handles stay open for the wait, and the array has exactly two entries.
    let status = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, millis) };
    match status {
        WAIT_FAILED => Err(io::Error::last_os_error()),
        WAIT_OBJECT_0 => Ok(Wake::TitleExited),
        value if value == WAIT_OBJECT_0 + 1 => Ok(Wake::Checkpoint),
        value => Ok(Wake::Unexpected(value)),
    }
}

struct Metadata<'a> {
    run_id: &'a str,
    pid: u32,
    binary: blake3::Hash,
    sequence: u64,
    requested_ns: u128,
}

fn save_checkpoint<W: Write>(
    path: &Path,
    metadata: &Metadata<'_>,
    checkpoint: &DirectCheckpoint,
    open_journal: impl FnOnce(&Path) -> io::Result<W>,
) -> io::Result<()> {
    fs::create_dir(path)?;
    let mut journal = BufWriter::with_capacity(64 * 1024, open_journal(&path.join("journal.vgjournal"))?);
    checkpoint.snapshot.write_to(&mut journal)?;
    journal.flush()?;
    drop(journal);

    let mut fields = new_file(&path.join("metadata.txt"))?;
    write_metadata(&mut fields, metadata, checkpoint)?;
    fields.flush()?;
    drop(fields);

    // Readers only accept directories with this marker. Failed attempts keep
    // any partial files for inspection and never consume live Journal data.
    new_file(&path.join("complete"))?;
    Ok(())
}

fn new_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

fn write_metadata(
    out: &mut impl Write,
    metadata: &Metadata<'_>,
    checkpoint: &DirectCheckpoint,
) -> io::Result<()> {
    writeln!(out, "metadata_version=2")?;
    writeln!(out, "run_id={}", metadata.run_id)?;
    writeln!(out, "pid={}", metadata.pid)?;
    writeln!(out, "binary_blake3={}", metadata.binary)?;
    writeln!(out, "victory_version={}", env!("CARGO_PKG_VERSION"))?;
    writeln!(out, "checkpoint_sequence={}", metadata.sequence)?;
    writeln!(out, "requested_unix_ns={}", metadata.requested_ns)?;
    let session = victory_hle::journal_diagnostics::session();
    writeln!(out, "session_id={}", session.id.as_deref().unwrap_or("unknown"))?;
    if let Some(start) = session.process_start_filetime {
        writeln!(out, "process_start_filetime_100ns={start}")?;
    }
    writeln!(out, "executable={}", session.executable.display())?;
    let (before, utc, after) = session.clock_anchor;
    writeln!(out, "clock_anchor_qpc_before={before}")?;
    writeln!(out, "clock_anchor_filetime_100ns={utc}")?;
    writeln!(out, "clock_anchor_qpc_after={after}")?;
    writeln!(out, "clock_source=QPC")?;
    writeln!(out, "clock_unit=counter_ticks")?;
    writeln!(out, "qpc_frequency_hz={}", victory_hle::journal_diagnostics::qpc_frequency())?;
    writeln!(out, "snapshot_frozen={}", checkpoint.snapshot.frozen)?;
    writeln!(out, "removal_race_possible={}", checkpoint.removal_race_possible())?;
    writeln!(out, "removal_samples_atomic=false")?;
    writeln!(out, "first_device_removed_hresult_valid={}", checkpoint.after.hresult.is_some())?;
    if let Some(hr) = checkpoint.after.hresult {
        writeln!(out, "first_device_removed_hresult={hr:#010x}")?;
    }
    write_observation(out, "before", checkpoint.before)?;
    write_observation(out, "after", checkpoint.after)?;

    let stats = checkpoint.stats;
    writeln!(out, "rolling_capacity={}", stats.capacity)?;
    writeln!(out, "rolling_retained={}", stats.retained)?;
    writeln!(out, "rolling_overwritten={}", stats.overwritten)?;
    writeln!(out, "rolling_rejected_full={}", stats.rejected_full)?;
    writeln!(out, "rolling_rejected_registrations={}", stats.rejected_registrations)?;
    writeln!(out, "rolling_unregistered_events={}", stats.unregistered_events)?;
    writeln!(out, "rolling_sample_frozen={}", stats.frozen)
}

fn write_observation(out: &mut impl Write, label: &str, sample: RemovalObservation) -> io::Result<()> {
    writeln!(out, "{label}_hresult_read_qpc={}", sample.hresult_read.ticks())?;
    writeln!(out, "{label}_hresult_valid={}", sample.hresult.is_some())?;
    if let Some(hr) = sample.hresult {
        writeln!(out, "{label}_hresult={hr:#010x}")?;
    }
    writeln!(out, "{label}_frozen_read_qpc={}", sample.frozen_read.ticks())?;
    writeln!(out, "{label}_frozen={}", sample.frozen)
}

#[cfg(test)]
#[path = "checkpoint_tests.rs"]
mod tests;

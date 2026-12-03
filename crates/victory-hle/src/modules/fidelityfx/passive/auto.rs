//! Keep FFX callbacks independent of the disk. A host worker writes bounded,
//! replaceable snapshots, including a last attempt when the run owner returns.

use super::{DISPATCH_CAPACITY, RUNTIME, Recorder, export};
use std::fs::{self, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::{Acquire, AcqRel, Relaxed}};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PERIOD: Duration = Duration::from_millis(500);
const FINAL_WAIT: Duration = Duration::from_secs(2);

pub(super) struct Window {
    name: &'static str,
    first: u64,
    last: u64,
    first_ms: AtomicU64,
    last_ms: AtomicU64,
    entered: AtomicU64,
    returned: AtomicU64,
}

impl Window {
    fn new(name: &'static str, first: u64, count: u64) -> io::Result<Self> {
        let last = count.checked_sub(1).and_then(|delta| first.checked_add(delta));
        if let Some(last) = last
            && first != 0 && count <= DISPATCH_CAPACITY as u64
        {
            return Ok(Self {
                name, first, last,
                first_ms: AtomicU64::new(u64::MAX),
                last_ms: AtomicU64::new(0),
                entered: AtomicU64::new(0),
                returned: AtomicU64::new(0),
            });
        }
        Err(invalid("window requires a positive dispatch ordinal and 1 to 64 calls"))
    }

    pub(super) fn contains(&self, dispatch: u64) -> bool {
        (self.first..=self.last).contains(&dispatch)
    }

    fn count(&self) -> u64 {
        self.last - self.first + 1
    }

    pub(super) fn enter(&self) {
        self.first_ms.fetch_min(now_ms(), Relaxed);
        self.entered.fetch_add(1, AcqRel);
    }

    pub(super) fn leave(&self) {
        self.last_ms.fetch_max(now_ms(), Relaxed);
        self.returned.fetch_add(1, AcqRel);
    }

    pub(super) fn progress(&self, closing_ms: Option<u64>) -> Progress {
        let returned = self.returned.load(Acquire);
        let entered = self.entered.load(Acquire);
        let completed = returned == self.count();
        let status = if completed {
            "finished"
        } else if closing_ms.is_some() {
            "closed_early"
        } else if entered == 0 {
            "waiting"
        } else {
            "open"
        };
        Progress {
            first: self.first, last: self.last, name: self.name, entered, returned, status,
            started_ms: (entered != 0).then(|| self.first_ms.load(Relaxed)),
            ended_ms: if completed { Some(self.last_ms.load(Relaxed)) } else { closing_ms },
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Progress {
    pub name: &'static str,
    pub first: u64,
    pub last: u64,
    pub entered: u64,
    pub returned: u64,
    pub status: &'static str,
    pub started_ms: Option<u64>,
    pub ended_ms: Option<u64>,
}

#[derive(Clone, Copy)]
pub(super) struct SnapshotInfo {
    pub progress: Progress,
    pub session_started_ms: u64,
    pub snapshot_ms: u64,
    pub sequence: u64,
    pub seen_dispatch_ordinal: u64,
    pub capture_closed_ms: Option<u64>,
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as u64)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn number(value: &str) -> io::Result<u64> {
    value.parse().map_err(|_| invalid("window values must be unsigned integers"))
}

pub(super) fn windows(startup: &str, target: Option<&str>) -> io::Result<Vec<Window>> {
    let startup = Window::new("startup", 1, number(startup)?)?;
    let target = target.map(|value| {
        let (first, count) = value.split_once(':').ok_or_else(|| invalid("target window uses first:count"))?;
        let target = Window::new("target", number(first)?, number(count)?)?;
        if target.first <= startup.last {
            return Err(invalid("target window must start after the startup window"));
        }
        Ok(target)
    }).transpose()?;
    let mut result = vec![startup];
    result.extend(target);
    Ok(result)
}

pub(super) fn dispatch_capacity(windows: &[Window]) -> usize {
    windows.iter().map(|window| window.count() as usize).sum()
}

/// Held by the host run owner, so its normal return or unwind requests a final
/// save. A process kill or abort preserves the most recent published snapshots.
pub struct Capture {
    closed: Arc<OnceLock<u64>>,
    stop: mpsc::Sender<()>,
    done: mpsc::Receiver<()>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.closed.set(now_ms());
        let _ = self.stop.send(());
        if self.done.recv_timeout(FINAL_WAIT) == Err(mpsc::RecvTimeoutError::Timeout) {
            tracing::warn!("FFX observation final save timed out");
        }
    }
}

pub(super) fn from_env() -> Option<Capture> {
    let root = std::env::var_os("VICTORY_FFX_OBSERVE_DIR")?;
    if !super::requested() {
        return None;
    }
    match start_from_env(PathBuf::from(root)) {
        Ok(capture) => Some(capture),
        Err(error) => {
            tracing::warn!(%error, "FFX observation automatic export unavailable");
            None
        }
    }
}

fn setting(name: &str) -> io::Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(invalid("window settings must be valid text")),
    }
}

fn start_from_env(root: PathBuf) -> io::Result<Capture> {
    if !root.is_absolute() {
        return Err(invalid("FFX observation output needs an absolute directory"));
    }
    victory_core::ensure_outside_repo(&root).map_err(io::Error::other)?;
    let settings = windows(
        setting("VICTORY_FFX_OBSERVE_STARTUP")?.as_deref().unwrap_or("32"),
        setting("VICTORY_FFX_OBSERVE_TARGET")?.as_deref(),
    )?;
    let recorder = Recorder::with_windows(super::CAPACITY, settings)
        .ok_or_else(|| io::Error::other("FFX observation recorder allocation failed"))?;
    let root = root.join(&recorder.session);
    let recorder = Arc::new(recorder);
    RUNTIME.set(Some(Arc::clone(&recorder)))
        .map_err(|_| io::Error::other("FFX recorder is already initialized"))?;
    start(recorder, root, PERIOD)
}

pub(super) fn start(
    recorder: Arc<Recorder>,
    root: PathBuf,
    period: Duration,
) -> io::Result<Capture> {
    let closed = Arc::new(OnceLock::new());
    let worker_closed = Arc::clone(&closed);
    let (stop, request) = mpsc::channel();
    let (ack, done) = mpsc::channel();
    thread::Builder::new().name("victory-ffx-observe".into()).spawn(move || {
        let mut sequence = 0;
        let mut directory_ready = false;
        let mut failed = false;
        let mut saved = None;
        loop {
            let closed = worker_closed.get().copied();
            let revision = recorder.revision.load(Acquire);
            if closed.is_some() || saved != Some(revision) {
                sequence += 1;
                let result = (|| {
                    if !directory_ready {
                        victory_core::ensure_outside_repo(&root).map_err(io::Error::other)?;
                        if let Some(parent) = root.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        fs::create_dir(&root)?;
                        directory_ready = true;
                        tracing::info!(directory = %root.display(), "FFX observation output");
                    }
                    let mut saved = save(&recorder, &root, sequence, closed);
                    if closed.is_some() {
                        for _ in 0..3 {
                            if !matches!(&saved, Err(error) if error.kind() == io::ErrorKind::WouldBlock) {
                                break;
                            }
                            thread::sleep(Duration::from_millis(20));
                            saved = save(&recorder, &root, sequence, closed);
                        }
                    }
                    saved
                })();
                if let Err(error) = result {
                    if !failed || closed.is_some() {
                        tracing::warn!(%error, directory = %root.display(), "FFX observation snapshot failed");
                    }
                    failed = true;
                } else {
                    saved = Some(revision);
                    failed = false;
                }
            }
            if closed.is_some() {
                break;
            }
            match request.recv_timeout(period) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let _ = ack.send(());
    })?;
    Ok(Capture { closed, stop, done })
}

pub(super) fn save(recorder: &Recorder, root: &Path, sequence: u64, closed: Option<u64>) -> io::Result<()> {
    // Snapshot metadata before copying. Observations that arrive during the copy
    // can appear in this file, so readers also have exact retained ordinals.
    let progress: Vec<_> = recorder.windows.iter().map(|w| w.progress(closed)).collect();
    let (lost, mut records) = recorder.snapshot().ok_or(io::ErrorKind::WouldBlock)?;
    records.sort_unstable_by_key(|event| event.seq);
    let snapshot_ms = now_ms();
    let mut status = Ok(());
    for (window, progress) in recorder.windows.iter().zip(progress) {
        let info = SnapshotInfo {
            progress, snapshot_ms, sequence, capture_closed_ms: closed,
            session_started_ms: recorder.started_ms,
            seen_dispatch_ordinal: recorder.seen_dispatches(),
        };
        let result = publish(root, window.name, |out| {
            export::write(out, &recorder.session, lost, &records, Some(info))
        });
        status = status.and(result);
    }
    status
}

pub(super) fn publish(root: &Path, name: &str, write: impl FnOnce(&mut BufWriter<fs::File>) -> io::Result<()>) -> io::Result<()> {
    let temp = root.join(format!(".{name}.tmp"));
    let destination = root.join(format!("{name}.json"));
    let file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
    let result = (|| {
        let mut out = BufWriter::new(file);
        write(&mut out)?;
        out.flush()?;
        out.get_ref().sync_all()?;
        drop(out);
        fs::rename(&temp, destination)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

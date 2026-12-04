//! The optional resource-memory worker. Never runs in a resource callback.

use std::{
    fs,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicBool, AtomicU64, Ordering}, mpsc::{self, Receiver, Sender}},
    thread,
    time::{Duration, Instant},
};
use victory_hle::memory_snapshot::{self as memory, Journal};

#[path = "resource_memory_json.rs"]
mod wire;

const ENABLE: &str = "VICTORY_RESOURCE_MEMORY_EVENTS";
const OUTPUT: &str = "VICTORY_RESOURCE_MEMORY_DIR";
const SECONDS: &str = "VICTORY_RESOURCE_MEMORY_SECONDS";
const INTERVAL: &str = "VICTORY_RESOURCE_MEMORY_INTERVAL";
const HISTORY_LIMIT: usize = 262_144;

struct Config {
    root: PathBuf,
    window: Duration,
    interval: Duration,
}

fn seconds(value: Option<&str>, default: u64, range: std::ops::RangeInclusive<u64>) -> io::Result<Duration> {
    let seconds = match value {
        Some(value) => value.parse().ok().filter(|seconds| range.contains(seconds))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("expected seconds in {range:?}")))?,
        None => default,
    };
    Ok(Duration::from_secs(seconds))
}

impl Config {
    fn from_env() -> io::Result<Self> {
        let root = std::env::var_os(OUTPUT).map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{OUTPUT} must be an absolute path")))?;
        let window = seconds(std::env::var(SECONDS).ok().as_deref(), 90, 5..=300)?;
        let interval = seconds(std::env::var(INTERVAL).ok().as_deref(), 10, 5..=120)?;
        Ok(Self { root, window, interval })
    }
}

pub(super) struct Capture {
    stop: Sender<()>,
    done: Receiver<()>,
}

impl Capture {
    pub(super) fn from_env() -> Option<Self> {
        if std::env::var(ENABLE).as_deref() != Ok("1") {
            return None;
        }
        Self::start().map_err(|error| eprintln!("resource memory snapshot unavailable ({error})")).ok()
    }

    fn start() -> io::Result<Self> {
        let cfg = Config::from_env()?;
        let identity = memory::identity();
        let root = cfg.root.join(format!("memory-{}-{}", identity.pid, identity.process_start_filetime.unwrap_or(0)));
        // Validate before making a directory, then use a fresh session directory.
        victory_core::ensure_outside_repo(&root).map_err(io::Error::other)?;
        fs::create_dir_all(&cfg.root)?;
        let root = cfg.root.canonicalize()?.join(root.file_name().unwrap());
        victory_core::ensure_outside_repo(&root).map_err(io::Error::other)?;
        fs::create_dir(&root)?;
        let (stop, request) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let (start, armed) = mpsc::channel();
        let output = root.clone();
        thread::Builder::new().name("victory-memory-snapshot".into()).spawn(move || {
            if let Ok(capture_start) = armed.recv() {
                worker(&cfg, &root, identity, &request, capture_start);
            }
            let _ = finished.send(());
        })?;
        let capture_start = memory::capture_clock_ticks();
        if !memory::begin_capture() {
            return Err(io::Error::other("the resource snapshot window could not be started"));
        }
        if start.send(capture_start).is_err() {
            memory::stop_capture();
            return Err(io::Error::other("the resource snapshot window could not be started"));
        }
        eprintln!("resource memory snapshot output {}", output.display());
        Ok(Self { stop, done })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if self.done.recv_timeout(Duration::from_secs(4)) == Err(mpsc::RecvTimeoutError::Timeout) {
            eprintln!("resource memory snapshot worker did not finish before shutdown");
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Progress {
    dropped_history: u64,
    failed_exports: u64,
    association_failures: u64,
    skipped_exports: u64,
}

fn ingest(journal: &mut Journal, batch: &mut Vec<memory::Record>, progress: &mut Progress, published: u64, lost: u64) {
    let to_keep = (HISTORY_LIMIT - journal.records.len()).min(batch.len());
    progress.dropped_history += (batch.len() - to_keep) as u64;
    journal.records.extend(batch.drain(..to_keep));
    batch.clear();
    journal.published_through = published;
    journal.lost_records = lost.saturating_add(progress.dropped_history);
}

struct WriteJob {
    sequence: u32,
    cut: u64,
    final_reason: Option<&'static str>,
    progress: Progress,
    journal: Journal,
    metrics: memory::Metrics,
}

fn worker(cfg: &Config, root: &Path, identity: memory::Identity, request: &Receiver<()>, capture_start: u64) {
    let start = Instant::now();
    let mut next = start;
    let mut journal = Journal { identity: Some(identity), records: Vec::with_capacity(HISTORY_LIMIT), ..Journal::default() };
    let mut batch = Vec::with_capacity(memory::PENDING_LIMIT);
    let mut progress = Progress::default();
    let mut sequence = 0u32;
    let (publish_jobs, waiting) = mpsc::sync_channel::<WriteJob>(1);
    let active_job = Arc::new(AtomicBool::new(false));
    let errors = Arc::new(AtomicU64::new(0));
    let writer_busy = active_job.clone();
    let write_errors = errors.clone();
    let destination = root.to_path_buf();
    let writer = thread::Builder::new().name("victory-memory-writer".into()).spawn(move || {
        while let Ok(job) = waiting.recv() {
            let ledger = memory::Ledger::replay(&job.journal);
            let snapshot = wire::Snapshot { sequence: job.sequence, capture_start, cut: job.cut, final_reason: job.final_reason,
                progress: &job.progress, journal: &job.journal, ledger: &ledger, metrics: &job.metrics };
            if let Err(error) = publish(&destination, job.sequence, |out| wire::snapshot(out, &snapshot)) {
                write_errors.fetch_add(1, Ordering::Relaxed);
                eprintln!("resource memory snapshot {} could not be published ({error})", job.sequence);
            }
            writer_busy.store(false, Ordering::Release);
        }
    });
    let Ok(writer) = writer else {
        memory::drain_capture(&mut batch, true);
        eprintln!("resource memory snapshot writer could not be started");
        return;
    };
    loop {
        let requested = !matches!(request.recv_timeout(Duration::from_millis(100)), Err(mpsc::RecvTimeoutError::Timeout));
        let now = Instant::now();
        let mut final_reason = if requested { Some("shutdown") }
            else if now.duration_since(start) >= cfg.window { Some("window_elapsed") }
            else { None };
        let (published, lost, associations, ticks) = memory::drain_capture(&mut batch, final_reason.is_some());
        progress.association_failures = associations;
        ingest(&mut journal, &mut batch, &mut progress, published, lost);
        let mut cut = ticks;
        if final_reason.is_none() && journal.records.len() == HISTORY_LIMIT {
            final_reason = Some("history_limit");
            let (published, lost, associations, ticks) = memory::drain_capture(&mut batch, true);
            progress.association_failures = associations;
            ingest(&mut journal, &mut batch, &mut progress, published, lost);
            cut = ticks;
        }
        if final_reason.is_some() || now >= next {
            let finished = final_reason.is_some();
            if finished || !active_job.swap(true, Ordering::AcqRel) {
                sequence += 1;
                progress.failed_exports = errors.load(Ordering::Relaxed);
                let job = WriteJob { sequence, cut, final_reason, progress,
                    journal: if finished { std::mem::take(&mut journal) } else { journal.clone() },
                    metrics: memory::sample_metrics() };
                let handed_off = if finished { publish_jobs.send(job).is_ok() } else { publish_jobs.try_send(job).is_ok() };
                if !handed_off {
                    eprintln!("resource memory snapshot writer disconnected or its queue is full");
                    break;
                }
            } else {
                progress.skipped_exports += 1;
            }
            next = now + cfg.interval;
            if finished { break; }
        }
    }
    if !batch.is_empty() { batch.clear(); }
    memory::drain_capture(&mut batch, true);
    drop(publish_jobs);
    if writer.join().is_err() { eprintln!("resource memory snapshot writer panicked"); }
}

fn publish(root: &Path, sequence: u32, write: impl FnOnce(&mut BufWriter<fs::File>) -> io::Result<()>) -> io::Result<()> {
    let destination = root.join(format!("snapshot-{sequence:04}.json"));
    let temporary = root.join(format!(".snapshot-{sequence:04}.part"));
    let file = fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
    let result = (|| {
        let mut writer = BufWriter::new(file);
        write(&mut writer)?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        drop(writer);
        // Publish the complete file without replacing an existing name.
        fs::hard_link(&temporary, &destination)?;
        let _ = fs::remove_file(&temporary);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_publication_is_atomic_and_does_not_replace_a_snapshot() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path();
        assert!(publish(path, 1, |writer| {
            writer.write_all(b"partial")?;
            Err(io::Error::other("interrupted export"))
        }).is_err());
        assert_eq!(fs::read_dir(path).unwrap().count(), 0);
        publish(path, 1, |out| out.write_all(b"{}")).unwrap();
        assert!(publish(path, 1, |out| out.write_all(b"new")).is_err());
        assert_eq!(fs::read(path.join("snapshot-0001.json")).unwrap(), b"{}");
        assert_eq!(fs::read_dir(path).unwrap().count(), 1);
    }

    #[test]
    fn capture_intervals_are_bounded() {
        assert_eq!(seconds(None, 90, 5..=300).unwrap(), Duration::from_secs(90));
        assert!(seconds(Some("0"), 90, 5..=300).is_err());
        assert!(seconds(Some("301"), 90, 5..=300).is_err());
        assert!(seconds(Some("NaN"), 90, 5..=300).is_err());
    }

    #[test]
    fn exceeding_history_cap_marks_the_prefix_incomplete() {
        let record = |sequence| memory::Record { sequence, ticks: 2, thread: 3,
            event: memory::Event::BackingCreated { id: memory::BackingId(4),
                owner: memory::Owner::RegisteredMirror, all_holds_observed: false } };
        let limit = HISTORY_LIMIT as u64;
        let mut journal = Journal { records: (1..=limit).map(record).collect(), ..Journal::default() };
        let mut next = vec![record(limit + 1), record(limit + 2)];
        let mut progress = Progress::default();
        ingest(&mut journal, &mut next, &mut progress, limit + 2, 3);
        assert_eq!(journal.records.len(), HISTORY_LIMIT);
        assert!(next.is_empty());
        assert_eq!(progress.dropped_history, 2);
        assert_eq!(journal.lost_records, 5);
        let ledger = memory::Ledger::replay(&journal);
        assert_eq!(ledger.transition_errors, 0);
        assert!(ledger.tainted());
    }
}


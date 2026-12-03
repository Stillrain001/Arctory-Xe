use super::*;

use std::sync::mpsc;
use victory_hle::journal_diagnostics::{
    CommandListIdentity, DirectKind, DirectTimeline, EventObject, ExecuteBatchId, FenceId,
    FenceResult, FenceTimeline, Journal, JournalSnapshot, QueueId, Timestamp,
};
use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForSingleObject};

#[test]
fn named_event_accepts_repeated_requests_and_title_exit_takes_priority() {
    let name = format!(r"Local\Victory-Journal-test-{}-{}", std::process::id(), unix_nanos().unwrap());
    let event = named_event(&name).unwrap();
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: the name is NUL-terminated and the event is kept alive.
    let trigger = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    assert!(!trigger.is_null());
    // SAFETY: OpenEventW gave us an owned handle.
    let trigger = unsafe { OwnedHandle::from_raw_handle(trigger) };
    let (exit, hold) = mpsc::channel::<()>();
    let title = std::thread::spawn(move || { let _ = hold.recv(); });
    for _ in 0..2 {
        // SAFETY: the trigger handle stays valid and has EVENT_MODIFY_STATE.
        assert_ne!(unsafe { SetEvent(trigger.as_raw_handle()) }, 0);
        assert_eq!(wait_for_request(title.as_raw_handle(), &event, 1000).unwrap(), Wake::Checkpoint);
        assert_eq!(wait_for_request(title.as_raw_handle(), &event, 0).unwrap(), Wake::Unexpected(WAIT_TIMEOUT));
    }
    drop(exit);
    // SAFETY: the title handle remains valid until join.
    assert_eq!(unsafe { WaitForSingleObject(title.as_raw_handle(), 1000) }, WAIT_OBJECT_0);
    // SAFETY: this is the same valid trigger handle.
    assert_ne!(unsafe { SetEvent(trigger.as_raw_handle()) }, 0);
    assert_eq!(wait_for_request(title.as_raw_handle(), &event, 1000).unwrap(), Wake::TitleExited);
    title.join().unwrap();
}

#[test]
fn disk_full_and_name_collision_allow_retry_without_consuming_events() {
    struct DiskFull;
    impl Write for DiskFull {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::StorageFull.into())
        }
        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }

    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::new_rolling(1, 16).unwrap();
    let mut p = journal.register_current(None).unwrap();
    let batch = ExecuteBatchId::allocate().unwrap();
    let queue = QueueId::allocate().unwrap();
    let list = CommandListIdentity::allocate().unwrap().recording();
    let fence = FenceId::allocate().unwrap();

    p.direct(DirectKind::ExecuteMember, Some(EventObject::CommandList(list)), None, [batch.get(), 0, 2]).unwrap();
    let begin = p.direct(DirectKind::ExecuteBegin, Some(EventObject::Queue(queue)), None, [batch.get(), 1, 1]).unwrap();
    let end = p.direct(DirectKind::ExecuteReturn, Some(EventObject::Queue(queue)), Some(begin), [batch.get(), 0, 0]).unwrap();
    let sig = p.direct(DirectKind::SignalBegin, Some(EventObject::Fence(fence)), Some(end), [queue.get(), 7, batch.get()]).unwrap();
    p.direct(DirectKind::SignalEnd, Some(EventObject::Fence(fence)), Some(sig), [queue.get(), 7, 0]).unwrap();

    let capture = || {
        let (snapshot, stats) = journal.try_checkpoint().unwrap();
        let observed = RemovalObservation {
            hresult: None, hresult_read: Timestamp::now(), frozen: false, frozen_read: Timestamp::now(),
        };
        DirectCheckpoint { snapshot, stats, before: observed, after: observed }
    };
    let mut metadata = Metadata {
        run_id: "test", pid: 123, binary: blake3::hash(b"test"), sequence: 1, requested_ns: 42,
    };

    let first = capture();
    let failed = dir.path().join("checkpoint-000001");
    let full = save_checkpoint(&failed, &metadata, &first, |_| Ok(DiskFull)).unwrap_err();
    assert_eq!(full.kind(), io::ErrorKind::StorageFull);
    assert!(!failed.join("complete").exists());
    assert_eq!(save_checkpoint(&failed, &metadata, &first, new_file).unwrap_err().kind(), io::ErrorKind::AlreadyExists);

    let second = capture();
    assert_eq!(first.snapshot, second.snapshot);
    assert_eq!(first.stats, second.stats);
    metadata.sequence = 2;
    let saved = dir.path().join("checkpoint-000002");
    save_checkpoint(&saved, &metadata, &second, new_file).unwrap();
    let file = fs::read(saved.join("journal.vgjournal")).unwrap();
    assert_eq!(file, second.snapshot.to_bytes());
    let parsed = JournalSnapshot::from_bytes(&file).unwrap();
    assert_eq!(parsed, first.snapshot);
    let direct = DirectTimeline::read(&parsed);
    assert!(direct.batches[&batch].complete());
    assert_eq!(direct.batches[&batch].members[&0].recording, Some(list));
    assert_eq!(direct.linked_batches(sig), [batch]);
    let fences = FenceTimeline::read(&parsed);
    assert_eq!(fences.value(fence, 7).next().unwrap().result, FenceResult::SignalAccepted);

    let saved_fields = fs::read_to_string(saved.join("metadata.txt")).unwrap();
    assert!(saved_fields.contains("rolling_retained=5\n"));
    assert!(saved_fields.contains("first_device_removed_hresult_valid=false\n"));
    assert!(saved_fields.contains("after_frozen_read_qpc="));
    assert!(saved.join("complete").is_file());
    assert!(!failed.join("complete").exists());
    assert_eq!(journal.drain(), first.snapshot);
}

#[test]
fn metadata_preserves_hresult_and_marks_a_racing_freeze() {
    let journal = Journal::new_rolling(1, 4).unwrap();
    let (snapshot, stats) = journal.try_checkpoint().unwrap();
    let before = RemovalObservation {
        hresult: None, hresult_read: Timestamp::now(), frozen: false, frozen_read: Timestamp::now(),
    };
    let after = RemovalObservation {
        hresult: Some(0x887a_0006), hresult_read: Timestamp::now(),
        frozen: true, frozen_read: Timestamp::now(),
    };
    let checkpoint = DirectCheckpoint { snapshot, stats, before, after };
    let metadata = Metadata {
        run_id: "test", pid: 123, binary: blake3::hash(b"test"), sequence: 3, requested_ns: 42,
    };
    let mut bytes = Vec::new();
    write_metadata(&mut bytes, &metadata, &checkpoint).unwrap();
    let fields = String::from_utf8(bytes).unwrap();
    for row in [
        "first_device_removed_hresult=0x887a0006",
        "first_device_removed_hresult_valid=true",
        "removal_race_possible=true",
        "snapshot_frozen=false",
        "after_frozen=true",
    ] {
        assert!(fields.lines().any(|line| line == row));
    }
}

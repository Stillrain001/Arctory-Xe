use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use windows::core::{Error, HRESULT};

use super::{append_device_removed, finish_host_failure};

const CHILD: &str = "VICTORY_TEST_REMOVAL_HOTFIX_CHILD";
const REASON: HRESULT = HRESULT(0x887a0006_u32 as i32);

struct CallbackReport(String);

fn callback(text: &str) -> ! {
    std::panic::panic_any(CallbackReport(text.into()));
}

fn report_removal(#[cfg(feature = "diagnostics")] queue: &super::direct_host::QueueTrace) {
    let error = Error::from_hresult(REASON);
    let expected = format!("synchronous queue Signal failed; device removed: {error}");
    let submitted = Mutex::new(42);
    let guard = submitted.lock().unwrap();
    let hook = OnceLock::<fn(&str) -> !>::new();
    hook.set(callback).unwrap();

    #[cfg(feature = "diagnostics")]
    use super::direct_host::removal_guard::ACTIVE;
    #[cfg(feature = "diagnostics")]
    ACTIVE.set(true);
    let result = std::panic::catch_unwind(|| {
        let mut text = "synchronous queue Signal failed".to_owned();
        append_device_removed(
            &mut text,
            &error,
            #[cfg(feature = "diagnostics")]
            queue,
        );
        finish_host_failure(&text, &hook);
    });
    #[cfg(feature = "diagnostics")]
    ACTIVE.set(false);

    let report = result.unwrap_err().downcast::<CallbackReport>()
        .expect("the original failure callback must run without a diagnostic operation panicking");
    assert_eq!(report.0, expected);
    assert!(report.0.to_ascii_lowercase().contains("887a0006"));
    assert_eq!(*guard, 42);
}

fn exercise_child(scenario: &str) {
    #[cfg(not(feature = "diagnostics"))]
    {
        assert!(matches!(scenario, "off" | "record"));
        report_removal();
    }
    #[cfg(feature = "diagnostics")]
    {
        use super::direct_host::{QueueTrace, removal_test_journal, removal_test_producer_tls_accessed};
        use crate::diagnostics::{DirectKind, EventKind, PublishError, direct_device_removed_hresult};

        let queue = QueueTrace::main();
        assert_eq!(direct_device_removed_hresult(), None);
        if scenario == "off" {
            assert!(removal_test_journal().is_none());
            assert!(!removal_test_producer_tls_accessed());
            report_removal(&queue);
            assert!(!removal_test_producer_tls_accessed());
            assert!(removal_test_journal().is_none());
            assert_eq!(direct_device_removed_hresult(), None);
            return;
        }
        let journal = removal_test_journal().expect("collector was enabled");
        assert!(!journal.snapshot().frozen);
        // Normal QueueCreated publication proves the TLS-access probe sees
        // real accesses. The fresh threads below must stay at zero accesses.
        assert!(removal_test_producer_tls_accessed());
        let prior = journal.snapshot().threads[0].events[0].id();
        let cold_fault = || {
            assert!(!removal_test_producer_tls_accessed());
            report_removal(&queue);
            assert!(!removal_test_producer_tls_accessed());
        };
        let fault_on_fresh_thread = || std::thread::scope(|threads| {
            threads.spawn(cold_fault).join().unwrap();
        });

        match scenario {
            "record" => report_removal(&queue),
            "cold" => fault_on_fresh_thread(),
            "registry_busy" => journal.with_removal_test_registry_held(fault_on_fresh_thread),
            "concurrent" => {
                const THREADS: usize = 8;
                let barrier = std::sync::Barrier::new(THREADS);
                std::thread::scope(|threads| {
                    for _ in 0..THREADS {
                        threads.spawn(|| {
                            barrier.wait();
                            cold_fault();
                        });
                    }
                });
            }
            "full" => {
                // The existing thread's ring is occupied by QueueCreated
                // followed by enough events to use every remaining slot.
                super::direct_host::fill_removal_test_channel();
                report_removal(&queue);
            }
            _ => panic!("unknown removal test scenario"),
        }

        let snapshot = crate::diagnostics::snapshot_direct_queue().expect("explicit snapshots remain available");
        assert!(snapshot.frozen);
        assert_eq!(snapshot.threads.len(), 1);
        let row = &snapshot.threads[0];
        assert_eq!(row.events[0].id(), prior);
        assert!(row.events.iter().all(|event| DirectKind::decode(event.kind) != Some(DirectKind::DeviceRemoved)));
        assert_eq!(row.events.len(), if scenario == "full" { 4096 } else { 1 });
        assert_eq!(row.dropped_full, 0);
        assert_eq!(snapshot.unregistered_events, 0);
        assert_eq!(snapshot.rejected_registrations, 0);

        assert_eq!(direct_device_removed_hresult(), Some(REASON.0 as u32));
        queue.removed(0);
        assert_eq!(direct_device_removed_hresult(), Some(REASON.0 as u32));
        let mut producer = super::direct_host::take_removal_test_producer();
        assert_eq!(producer.record(EventKind::OBJECT_CREATED, None, None), Err(PublishError::Frozen));
    }
}

#[test]
fn removal_hotfix_preserves_report_without_snapshot_or_io() {
    if let Ok(scenario) = std::env::var(CHILD) {
        exercise_child(&scenario);
        let mut entries = std::fs::read_dir(std::env::temp_dir()).unwrap();
        assert!(entries.next().is_none(), "device removal wrote to its temporary directory");
        return;
    }
    // Fresh processes isolate the real OnceLock opt-in, TLS producer and
    // Windows temp-directory selection without mutating the test process env.
    if cfg!(feature = "diagnostics") {
        for scenario in ["off", "record", "cold", "registry_busy", "full", "concurrent"] {
            run_child(scenario);
        }
    } else {
        for scenario in ["off", "record"] {
            run_child(scenario);
        }
    }
}

fn run_child(scenario: &str) {
    let stamp = crate::diagnostics::Timestamp::now().ticks();
    let directory = std::env::temp_dir().join(format!("victory-removal-test-{}-{stamp}-{scenario}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "host::removal_tests::removal_hotfix_preserves_report_without_snapshot_or_io", "--nocapture"])
        .env(CHILD, scenario)
        .env_remove("VICTORY_AB")
        .env("VICTORY_DIRECT_JOURNAL", if scenario == "off" { "0" } else { "1" })
        .env("TMP", &directory)
        .env("TEMP", &directory)
        .output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{scenario}: {stdout}\n{stderr}");
    assert!(stdout.contains("1 passed"), "{scenario} did not run: {stdout}");
    assert!(stderr.contains("host GPU failure: synchronous queue Signal failed; device removed:"), "{scenario}: {stderr}");
    assert_no_files(&directory);
    std::fs::remove_dir(directory).unwrap();
}

fn assert_no_files(directory: &Path) {
    assert!(std::fs::read_dir(directory).unwrap().next().is_none());
}

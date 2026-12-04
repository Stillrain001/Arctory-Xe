//! Versioned JSON writer for the snapshot worker. u64 and byte counts use decimal strings.

use super::Progress;
use std::{fmt::Display, io::{self, Write}};
use victory_hle::memory_snapshot::{Holder, Journal, Ledger, Metrics, Owner, State, Totals};

pub(super) struct Snapshot<'a> {
    pub sequence: u32,
    pub capture_start: u64,
    pub cut: u64,
    pub final_reason: Option<&'static str>,
    pub progress: &'a Progress,
    pub journal: &'a Journal,
    pub ledger: &'a Ledger,
    pub metrics: &'a Metrics,
}

fn number(value: impl Display) -> String { format!("\"{value}\"") }
fn optional(value: Option<impl Display>) -> String { value.map_or_else(|| "null".into(), number) }

fn text(out: &mut impl Write, value: &str) -> io::Result<()> {
    write!(out, "\"")?;
    for c in value.chars() {
        match c {
            '"' => write!(out, "\\\"")?,
            '\\' => write!(out, "\\\\")?,
            c if c < ' ' => write!(out, "\\u{:04x}", u32::from(c))?,
            c => write!(out, "{c}")?,
        }
    }
    write!(out, "\"")
}

fn comma(out: &mut impl Write, index: usize) -> io::Result<()> {
    if index == 0 { Ok(()) } else { write!(out, ",") }
}

fn totals(out: &mut impl Write, values: &Totals) -> io::Result<()> {
    write!(out, r#"{{"active_bytes":"{}","list_held_bytes":"{}","retired_bytes":"{}","pool_idle_bytes":"{}","unknown_known_capacity_bytes":"{}"}}"#,
        values.active, values.list_held, values.retired, values.pool_idle, values.unknown_known_capacity)
}

const OWNERS: [Owner; 11] = [
    Owner::HostTexture, Owner::LooseMirror, Owner::RegisteredMirror, Owner::TextureHeap,
    Owner::SharedHeap, Owner::UploadHeap, Owner::StagingHeap, Owner::Staging,
    Owner::Upload, Owner::Scratch, Owner::Send,
];

pub(super) fn snapshot(out: &mut impl Write, shot: &Snapshot<'_>) -> io::Result<()> {
    let ledger = shot.ledger;
    write!(out, r#"{{"schema":"arctory.runtime_memory_snapshot.v1","sequence":{},"start_qpc":"{}","cut_qpc":"{}","end_reason":"{}","identity":"#,
        shot.sequence, shot.capture_start, shot.cut, shot.final_reason.unwrap_or("periodic"))?;
    if let Some(id) = &shot.journal.identity {
        write!(out, r#"{{"pid":{},"creation_filetime":{},"qpc_hz":"{}","session_id":"#, id.pid,
            optional(id.process_start_filetime), id.qpc_frequency)?;
        if let Some(session) = &id.session_id { text(out, session)?; } else { write!(out, "null")?; }
        write!(out, "}}")?;
    } else {
        write!(out, "null")?;
    }
    write!(out, r#","coverage":{{"selected_paths_only":true,"recorded_prefix_tainted":{},"native_identity_lookup_degraded":{},"published_through":"{}","retained_records":{},"lost_records":"{}","history_limit_drops":"{}","sequence_errors":"{}","transition_errors":"{}","unsupported_recordings":{},"failed_exports":"{}","invalidated_native_shards":"{}","skipped_periodic_exports":"{}","unknown_reasons":["unregistered_native_backing","native_heap_or_com_final_release","opaque_holds","actual_gpu_access","per_resource_residency"]}}"#,
        ledger.tainted(), shot.progress.association_failures != 0, shot.journal.published_through, shot.journal.records.len(),
        ledger.lost_records, shot.progress.dropped_history, ledger.sequence_errors,
        ledger.transition_errors, ledger.unsupported_recordings.len(), shot.progress.failed_exports, shot.progress.association_failures, shot.progress.skipped_exports)?;

    write!(out, ",\"backings\":[")?;
    for (index, (id, backing)) in ledger.backings.iter().enumerate() {
        comma(out, index)?;
        write!(out, r#"{{"id":"{}","owner":"{:?}","state":"{:?}","created_qpc":"{}","retired_qpc":{},"pool_ready_qpc":{},"released_qpc":{},"end_unobserved_qpc":{},"heap_kind":"#,
            id.0, backing.owner, ledger.state(*id), backing.created_ticks, optional(backing.retired_ticks),
            optional(backing.pool_ready_ticks), optional(backing.released_ticks), optional(backing.end_unobserved_ticks))?;
        if let Some(kind) = ledger.heaps.get(id) { write!(out, "\"{kind:?}\"")?; } else { write!(out, "null")?; }
        if let Some(capacity) = backing.capacity {
            write!(out, r#","capacity":{{"bytes":"{}","kind":"{:?}"}}}}"#, capacity.bytes, capacity.kind)?;
        } else {
            write!(out, ",\"capacity\":null}}")?;
        }
    }
    write!(out, "],\"leases\":[")?;
    for (index, (id, lease)) in ledger.leases.iter().enumerate() {
        comma(out, index)?;
        write!(out, r#"{{"id":"{}","parent_id":"{}","offset_bytes":"{}","span_bytes":"{}","phase":"{:?}","state":"{:?}","created_qpc":"{}","changed_qpc":"{}"}}"#,
            id.0, lease.parent.0, lease.offset, lease.bytes, lease.phase, ledger.lease_state(*id), lease.created_ticks, lease.changed_ticks)?;
    }
    write!(out, "],\"resources\":[")?;
    for (index, (id, resource)) in ledger.resources.iter().enumerate() {
        comma(out, index)?;
        write!(out, r#"{{"id":"{}","owner":"{:?}","wrapper_serial":"{}","logical_bytes":{},"created_qpc":"{}","ended_qpc":{},"cached_idle":{},"relations":["#,
            id.0, resource.owner, resource.wrapper_serial, optional(resource.logical_bytes),
            resource.created_ticks, optional(resource.ended_ticks), resource.idle)?;
        for (edge, (side, parent)) in resource.relations.iter().enumerate() {
            comma(out, edge)?;
            let lease = ledger.lease_relations.get(&(*id, *side)).map(|lease| lease.0);
            write!(out, r#"{{"side":"{side:?}","backing_id":"{}","lease_id":{}}}"#, parent.0, optional(lease))?;
        }
        write!(out, "],\"unresolved\":[")?;
        for (index, side) in resource.unresolved.iter().enumerate() {
            comma(out, index)?;
            write!(out, "\"{side:?}\"")?;
        }
        write!(out, "],\"holds\":[")?;
        for (index, hold) in resource.holds.iter().enumerate() {
            comma(out, index)?;
            match hold {
                Holder::Owner => write!(out, r#"{{"kind":"owner"}}"#)?,
                Holder::Recording { list, generation } => write!(out, r#"{{"kind":"recording","list":"{list}","generation":"{generation}"}}"#)?,
                Holder::Submission(id) => write!(out, r#"{{"kind":"submission","id":"{id}"}}"#)?,
                Holder::Opaque(id) => write!(out, r#"{{"kind":"opaque","id":"{id}"}}"#)?,
            }
        }
        write!(out, "]}}")?;
    }
    write!(out, "],\"recordings\":[")?;
    for (index, (id, recording)) in ledger.recordings.iter().enumerate() {
        comma(out, index)?;
        write!(out, r#"{{"list":"{}","generation":"{}","phase":"{:?}","in_flight":{}}}"#, id.list, id.generation, recording.phase, recording.in_flight)?;
    }
    write!(out, "],\"submissions\":[")?;
    for (index, (id, submission)) in ledger.submissions.iter().enumerate() {
        comma(out, index)?;
        write!(out, r#"{{"id":"{id}","list":"{}","generation":"{}","fence":"{}","target":"{}","submitted_qpc":"{}","fence_qpc":{},"finished_qpc":{}}}"#,
            submission.recording.list, submission.recording.generation, submission.point.fence, submission.point.value,
            submission.submitted_ticks, optional(submission.fence_reached_ticks), optional(submission.finished_ticks))?;
    }

    write!(out, "],\"owner_totals\":[")?;
    for (index, &owner) in OWNERS.iter().enumerate() {
        comma(out, index)?;
        let bytes = ledger.totals(owner);
        let live = ledger.resources.values().filter(|r| r.owner == owner && r.ended_ticks.is_none());
        let resources = live.clone().count();
        let (requested, requested_idle) = live.fold((0u128, 0u128), |(all, idle), resource| {
            let size = u128::from(resource.logical_bytes.unwrap_or(0));
            (all + size, idle + if resource.idle { size } else { 0 })
        });
        let backings = ledger.backings.iter().filter(|(id,b)| b.owner == owner && ledger.state(**id) != State::Released).count();
        write!(out, r#"{{"owner":"{owner:?}","live_logical_resources":{resources},"live_logical_requested_bytes":"{requested}","idle_logical_requested_bytes":"{requested_idle}","backing_records_not_confirmed_released":{backings},"unresolved_logical_sides":{},"unknown_capacity_backings":{},"cpu_private_commit":"#,
            bytes.unresolved_logical_sides, bytes.unknown_capacity_count)?;
        totals(out, &bytes.private_commit)?;
        write!(out, ",\"dxgi_local_committed_texture_layout_intent\":")?;
        totals(out, &bytes.d3d12_layout)?;
        write!(out, ",\"dxgi_local_texture_heap_intent\":")?;
        totals(out, &bytes.texture_heaps)?;
        write!(out, ",\"shared_backing_heap\":")?;
        totals(out, &bytes.shared_heaps)?;
        write!(out, ",\"dxgi_non_local_upload_heap_intent\":")?;
        totals(out, &bytes.upload_heaps)?;
        write!(out, ",\"staging_allocator_span\":")?;
        totals(out, &bytes.staging_spans)?;
        write!(out, "}}")?;
    }
    write!(out, "],\"metrics\":")?;
    metrics(out, shot.metrics)?;
    writeln!(out, ",\"publication_complete\":true}}")
}

fn bracket(out: &mut impl Write, name: &str, qpc: [u64; 2]) -> io::Result<()> {
    write!(out, r#""{name}":{{"qpc":["{}","{}"],"value":"#, qpc[0], qpc[1])
}

fn metrics(out: &mut impl Write, sample: &Metrics) -> io::Result<()> {
    write!(out, "{{")?;
    bracket(out, "process", sample.process.qpc)?;
    if let Some(value) = &sample.process.value {
        write!(out, r#"{{"private_bytes":"{}","working_set_bytes":"{}"}}"#, value.private_bytes, value.working_set_bytes)?;
    } else { write!(out, "null")?; }
    write!(out, "}},")?;
    bracket(out, "system", sample.system.qpc)?;
    if let Some(value) = &sample.system.value {
        write!(out, r#"{{"commit_bytes":"{}","commit_limit_bytes":"{}","physical_available_bytes":"{}"}}"#,
            value.commit_bytes, value.commit_limit_bytes, value.physical_available_bytes)?;
    } else { write!(out, "null")?; }
    write!(out, "}},")?;
    bracket(out, "dxgi", sample.dxgi.qpc)?;
    if let Some(groups) = &sample.dxgi.value {
        write!(out, r#"{{"node":0"#)?;
        for (name, [budget, usage, available, reserved]) in ["local", "non_local"].into_iter().zip(groups) {
            write!(out, r#","{name}":{{"budget_bytes":"{budget}","usage_bytes":"{usage}","available_reservation_bytes":"{available}","reserved_bytes":"{reserved}"}}"#)?;
        }
        write!(out, "}}")?;
    } else { write!(out, "null")?; }
    write!(out, "}}}}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use victory_hle::memory_snapshot::{BackingId, Event, HeapKind, LeaseId, PoolEvent, Record, Sample};

    #[test]
    fn resource_memory_snapshot_example() {
        let parent = BackingId(9_007_199_254_740_993);
        let events = [
            Event::Pool(PoolEvent::HeapCreated { id: parent, kind: HeapKind::Shared, bytes: 256 }),
            Event::Pool(PoolEvent::LeaseAcquired { id: LeaseId(7), parent, offset: 0, bytes: 64 }),
        ];
        let journal = Journal {
            records: events.into_iter().enumerate().map(|(i, event)| Record {
                sequence: i as u64 + 1, ticks: 3, thread: 1, event,
            }).collect(),
            published_through: 2,
            ..Journal::default()
        };
        let ledger = Ledger::replay(&journal);
        let metrics = Metrics {
            process: Sample { qpc: [5, 6], value: None },
            system: Sample { qpc: [7, 8], value: None },
            dxgi: Sample { qpc: [9, 10], value: Some([[20, 30, 40, 50], [60, 70, 80, 90]]) },
        };
        let mut bytes = Vec::new();
        snapshot(&mut bytes, &Snapshot {
            sequence: 1, capture_start: 2, cut: 4, final_reason: Some("shutdown"), progress: &Progress::default(),
            journal: &journal, ledger: &ledger, metrics: &metrics,
        }).unwrap();
        let json = String::from_utf8(bytes).unwrap();
        assert!(json.contains(r#""parent_id":"9007199254740993""#));
        assert!(json.contains(r#""start_qpc":"2","cut_qpc":"4""#));
        assert!(json.contains(r#""shared_backing_heap":{"active_bytes":"64","list_held_bytes":"0","retired_bytes":"0","pool_idle_bytes":"192""#));
        assert!(json.contains(r#""coverage":{"selected_paths_only":true,"recorded_prefix_tainted":false"#));
        assert!(json.contains(r#""publication_complete":true"#));
        println!("RESOURCE_MEMORY_JSON_TEST {json}");
    }
}


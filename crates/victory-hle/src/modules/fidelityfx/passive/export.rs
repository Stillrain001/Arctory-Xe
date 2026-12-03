//! Serialize CPU-side observations for the existing passive correlation tool.
//! A completed FFX call establishes no host resource identity or GPU ordering.
//! The bundle carries only call anchors, with the full call log in a sidecar.

use std::io::{self, Write};

use super::{DispatchRaw, Event, EventKind, Source, auto::SnapshotInfo};

pub(super) fn write(
    out: &mut impl Write,
    session: &str,
    lost: u64,
    records: &[Event],
    info: Option<SnapshotInfo>,
) -> io::Result<()> {
    out.write_all(b"{\"version\":1,\"session\":")?;
    string(out, session)?;
    write!(out, ",\"coverage\":{{\"complete\":false,\"dropped\":{lost}}}")?;
    let in_window = |event: &&Event| match (info, event.dispatch_ordinal) {
        (Some(info), Some(ordinal)) => (info.progress.first..=info.progress.last).contains(&ordinal),
        _ => true,
    };
    let records = || records.iter().filter(in_window);
    if let Some(info) = info {
        capture(out, info, records().filter(|event| event.dispatch_ordinal.is_some()).count(), dispatches(records()).count())?;
    }

    #[cfg(feature = "diagnostics")]
    process(out)?;
    out.write_all(b",\"events\":[")?;
    for (index, (event, _)) in dispatches(records()).enumerate() {
        comma(out, index)?;
        write!(
            out,
            "{{\"id\":\"ffx-entry-{}\",\"kind\":\"dispatch\",\"after\":[],\"executed\":false}}",
            event.seq,
        )?;
    }

    out.write_all(b"],\"dispatches\":[")?;
    for (index, (event, raw)) in dispatches(records()).enumerate() {
        comma(out, index)?;
        dispatch(out, event, raw)?;
    }

    out.write_all(b"],\"calls\":[")?;
    for (index, event) in records().enumerate() {
        comma(out, index)?;
        call(out, event)?;
    }
    out.write_all(b"]}\n")
}

fn dispatches<'a>(records: impl Iterator<Item = &'a Event>) -> impl Iterator<Item = (&'a Event, &'a DispatchRaw)> {
    records.filter_map(|event| match &event.kind {
        EventKind::Dispatch(Some(raw)) => Some((event, raw)),
        _ => None,
    })
}

fn capture(out: &mut impl Write, info: SnapshotInfo, retained: usize, decoded: usize) -> io::Result<()> {
    let progress = info.progress;
    let returned = progress.returned.max(retained as u64);
    write!(
        out,
        ",\"capture\":{{\"window\":\"{}\",\"status\":\"{}\",\"first_dispatch\":{},\"last_dispatch\":{},\
         \"entered\":{},\"returned\":{returned},\"retained\":{retained},\"decoded\":{decoded},\
         \"missing_returned\":{},\"session_started_unix_ms\":{},\"snapshot_unix_ms\":{},\
         \"snapshot_sequence\":{},\"seen_dispatch_ordinal\":{},\"started_unix_ms\":",
        progress.name, progress.status, progress.first, progress.last, progress.entered.max(returned),
        returned.saturating_sub(retained as u64), info.session_started_ms, info.snapshot_ms,
        info.sequence, info.seen_dispatch_ordinal,
    )?;
    optional_number(out, progress.started_ms)?;
    out.write_all(b",\"ended_unix_ms\":")?;
    optional_number(out, progress.ended_ms)?;
    out.write_all(b",\"capture_closed_unix_ms\":")?;
    optional_number(out, info.capture_closed_ms)?;
    out.write_all(b"}")
}

#[cfg(feature = "diagnostics")]
fn process(out: &mut impl Write) -> io::Result<()> {
    let process = victory_gpu::diagnostics::session();
    let (before, utc, after) = process.clock_anchor;
    out.write_all(b",\"process\":{\"session_id\":")?;
    if let Some(id) = &process.id {
        string(out, id)?;
    } else {
        out.write_all(b"null")?;
    }
    write!(out, ",\"pid\":{},\"clock_source\":\"QPC\",\"qpc_frequency_hz\":{},\
        \"clock_anchor_qpc_before\":{before},\"clock_anchor_filetime_100ns\":{utc},\
        \"clock_anchor_qpc_after\":{after},\"process_start_filetime_100ns\":",
        process.pid, victory_gpu::diagnostics::qpc_frequency(),
    )?;
    optional_number(out, process.process_start_filetime)?;
    out.write_all(b"}")
}

fn optional_number(out: &mut impl Write, value: Option<u64>) -> io::Result<()> {
    match value {
        Some(value) => write!(out, "{value}"),
        None => out.write_all(b"null"),
    }
}

fn dispatch(out: &mut impl Write, event: &Event, raw: &DispatchRaw) -> io::Result<()> {
    out.write_all(b"{\"context\":")?;
    match (event.handle, event.generation) {
        (Some(handle), Some(generation)) => write!(
            out,
            "{{\"id\":\"ffx-{:#x}-{handle:#x}\",\"generation\":{generation}}},\"context_status\":\"observed\"",
            event.provider,
        )?,
        _ => write!(
            out,
            "{{\"id\":\"unresolved-{}\",\"generation\":0}},\"context_status\":\"unknown\"",
            event.seq,
        )?,
    }
    write!(
        out,
        ",\"dispatch_id\":\"ffx-dispatch-{seq}\",\"entry_event\":\"ffx-entry-{seq}\",\
         \"writer_event\":null,\"first_consumer\":null,\"first_consumer_status\":\"pending\",",
        seq = event.seq,
    )?;
    common(out, event)?;
    out.write_all(b",\"guest_list\":")?;
    address(out, raw.guest_list)?;
    out.write_all(b",\"upscale_desc\":")?;
    address(out, raw.address)?;
    out.write_all(b",\"upscale_desc_next\":")?;
    address(out, raw.next)?;
    // The fixed-size arrays contain only u32 values. Their Debug form is JSON.
    write!(
        out,
        ",\"jitter_bits\":{:?},\"motion_scale_bits\":{:?},\
         \"render_size\":{:?},\"upscale_size\":{:?},\
         \"enable_sharpening_raw\":{},\"sharpness_bits\":{},\"frame_time_delta_bits\":{},\
         \"pre_exposure_bits\":{},\"reset_history_raw\":{},\"camera_near_bits\":{},\
         \"camera_far_bits\":{},\"camera_fov_bits\":{},\"view_space_to_meters_bits\":{},\
         \"flags\":{},\"slots\":[",
        raw.jitter_bits,
        raw.motion_scale_bits,
        raw.render_size,
        raw.upscale_size,
        raw.enable_sharpening,
        raw.sharpness_bits,
        raw.frame_time_delta_bits,
        raw.pre_exposure_bits,
        raw.reset_history,
        raw.camera_near_bits,
        raw.camera_far_bits,
        raw.camera_fov_bits,
        raw.view_space_to_meters_bits,
        raw.flags,
    )?;
    for (index, slot) in raw.slots.iter().enumerate() {
        comma(out, index)?;
        let present = slot.guest_address != 0;
        let host_status = if present { "pending" } else { "absent" };
        write!(
            out,
            "{{\"index\":{index},\"present\":{present},\"guest\":null,\"guest_address\":",
        )?;
        address(out, slot.guest_address)?;
        write!(
            out,
            ",\"ffx_description\":{:?},\"ffx_state\":{},\"host\":null,\
             \"host_status\":\"{host_status}\",\"allocation_epoch\":null,\
             \"producer\":null,\"queue\":null,\"subresource\":null,\"resolution\":",
            slot.description,
            slot.state,
        )?;
        if let Some(serial) = slot.resolution.first_serial {
            let status = if slot.resolution.ambiguous { "ambiguous" } else { "observed" };
            write!(
                out,
                "{{\"status\":\"{status}\",\"source\":\"same_thread_hosted_with\",\"first_host_serial\":{serial}}}",
            )?;
        } else {
            out.write_all(b"null")?;
        }
        out.write_all(b"}")?;
    }
    out.write_all(b"]}")
}

fn call(out: &mut impl Write, event: &Event) -> io::Result<()> {
    let operation = match event.kind {
        EventKind::Create(_) => "create",
        EventKind::Dispatch(_) => "dispatch",
        EventKind::Destroy => "destroy",
    };
    write!(out, "{{\"operation\":\"{operation}\",")?;
    common(out, event)?;
    match &event.kind {
        EventKind::Create(Some(raw)) => {
            out.write_all(b",\"create_desc\":{\"address\":")?;
            address(out, raw.address)?;
            out.write_all(b",\"next\":")?;
            address(out, raw.next)?;
            write!(
                out,
                ",\"flags\":{},\"max_render\":{:?},\"max_output\":{:?},\"message\":",
                raw.flags, raw.max_render, raw.max_output,
            )?;
            address(out, raw.message)?;
            out.write_all(b"}")?;
        }
        EventKind::Create(None) => out.write_all(b",\"create_desc\":null")?,
        EventKind::Dispatch(raw) => write!(
            out,
            ",\"dispatch_id\":\"ffx-dispatch-{}\",\"snapshot_status\":\"{}\"",
            event.seq,
            if raw.is_some() { "observed" } else { "unknown" },
        )?,
        EventKind::Destroy => {}
    }
    out.write_all(b"}")
}

fn common(out: &mut impl Write, event: &Event) -> io::Result<()> {
    let source = match event.source {
        Source::Static => "static",
        Source::Dynamic => "dynamic",
    };
    write!(
        out,
        "\"call_sequence\":{},\"source\":\"{source}\",\"thread_id\":{},\
         \"result\":{},\"provider\":",
        event.seq, event.thread_id, event.result,
    )?;
    address(out, event.provider)?;
    out.write_all(b",\"dispatch_ordinal\":")?;
    optional_number(out, event.dispatch_ordinal)?;
    out.write_all(b",\"context_slot\":")?;
    address(out, event.context_slot)?;
    out.write_all(b",\"entry_qpc\":")?;
    optional_number(out, event.entry_qpc)?;
    out.write_all(b",\"return_qpc\":")?;
    optional_number(out, event.return_qpc)?;
    out.write_all(b",\"descriptor\":")?;
    address(out, event.desc)?;
    out.write_all(b",\"memory\":")?;
    address(out, event.memory)?;
    out.write_all(b",\"context_handle\":")?;
    address(out, event.handle.unwrap_or(0))?;
    out.write_all(b",\"context_id\":")?;
    match (event.handle, event.generation) {
        (Some(handle), Some(_)) => write!(out, "\"ffx-{:#x}-{handle:#x}\"", event.provider)?,
        _ => out.write_all(b"null")?,
    }
    out.write_all(b",\"context_generation\":")?;
    match event.generation {
        Some(generation) => write!(out, "{generation}"),
        None => out.write_all(b"null"),
    }
}

fn comma(out: &mut impl Write, index: usize) -> io::Result<()> {
    if index == 0 { Ok(()) } else { out.write_all(b",") }
}

fn address(out: &mut impl Write, value: usize) -> io::Result<()> {
    if value == 0 { out.write_all(b"null") } else { write!(out, "\"{value:#x}\"") }
}

fn string(out: &mut impl Write, value: &str) -> io::Result<()> {
    out.write_all(b"\"")?;
    let mut utf8 = [0; 4];
    for ch in value.chars() {
        match ch {
            '"' => out.write_all(b"\\\"")?,
            '\\' => out.write_all(b"\\\\")?,
            '\u{0}'..='\u{1f}' => write!(out, "\\u{:04x}", ch as u32)?,
            _ => out.write_all(ch.encode_utf8(&mut utf8).as_bytes())?,
        }
    }
    out.write_all(b"\"")
}


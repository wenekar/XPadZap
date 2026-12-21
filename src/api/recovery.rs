//! Device-free analysis of one legacy Series failure. Evidence describes an
//! earlier process, not the current device. This module cannot open a USB link,
//! replace a journal, clear a stop marker, or grant a write approval.
use super::*;
use std::fs::File;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

fn load(path: &Path, limit: u64, private: bool) -> Result<Vec<u8>, &'static str> {
    let file = File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path).map_err(|_| "missing or inaccessible file")?;
    let m = file.metadata().map_err(|_| "cannot inspect file")?;
    if !m.is_file() || m.len() > limit { return Err("unexpected file type or size"); }
    if private && (m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o7777 != 0o600 || m.nlink() != 1) {
        return Err("unexpected private record permissions or links");
    }
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data).map_err(|_| "cannot read file")?;
    if data.len() as u64 != m.len() { return Err("file changed during read"); }
    Ok(data)
}

fn legacy_fault() -> proto::Fault {
    proto::Fault { code: "inconsistent-stages", detail: proto::recovery::STOP.into(), stage: Some(3),
        block_addr: None, status: None, state: proto::State::Untouched }
}

// A legacy journal has no persistent device binding. Require the exact failed
// record and the two complete sessions even for the offline rehearsal.
fn assess<'a>(dir: &Path, system: &Path, name: &str, data: &'a [u8]) -> Result<proto::Plan<'a>, &'static str> {
    let (img, plan) = eligible_plan(name, data, None).map_err(|_| "unrecognized firmware file")?;
    if (img.vid, img.pid, img.major, img.minor, img.build) != (0x045e, 0x0b12, 5, 23, 6) {
        return Err("requires the pinned Series 1914 MERL 5.23.6 file");
    }
    let model = known::model_for_pid(img.pid).ok_or("unknown controller")?;
    let marker = system.join(journal::STOP);
    let path = dir.join(journal::NAME);
    load(&marker, 0, true).map_err(|_| "missing or invalid shared stop marker")?;
    let raw = load(&path, 8192, true)?;
    let record: Value = serde_json::from_slice(&raw).map_err(|_| "invalid journal")?;
    let started = record["started"].as_u64().filter(|&s| s > 0).ok_or("missing start time")?;
    let trace = Path::new(record["trace"].as_str().ok_or("missing trace")?);
    let stamp = trace.file_name().and_then(|s| s.to_str()).and_then(|s| s.strip_prefix("xpadzap-trace-"))
        .and_then(|s| s.strip_suffix(".txt")).and_then(|s| s.parse::<u64>().ok()).ok_or("invalid trace name")?;
    if !dir.is_absolute() || trace != dir.join(format!("xpadzap-trace-{stamp}.txt"))
        || !(started..=started.saturating_add(180)).contains(&(stamp / 1_000_000_000)) {
        return Err("trace is not local to this attempt");
    }
    let fault = legacy_fault();
    let expected = json!({"state":"failed", "model":"MERL", "file":name, "started":started,
        "from":"5.9.2709", "to":"5.23.6", "trace":trace, "fault":fault.json(), "error":fault.detail});
    // The original writer emits compact JSON. Exact equality also rejects duplicate keys.
    if expected.to_string().as_bytes() != raw { return Err("not the legacy pre-data Series stop"); }
    let text = load(trace, 16_384, true)?;
    let header = report_header(name, data, model, (img.vid, img.pid, 0x0509), &img, &plan, Some(&fault));
    // The legacy stop predates this fork's protocol 2 version bump. Never
    // match an arbitrary release or re-label a newly generated trace.
    let prefix = trace_prefix("0.1.0", &header, &fault.detail);
    let body = std::str::from_utf8(&text).ok().and_then(|s| s.strip_prefix(&prefix)).ok_or("trace header mismatch")?;
    if !proto::recovery::matches_stop(&plan, body) { return Err("incomplete or different packet sequence"); }
    if load(&path, 8192, true)? != raw || load(trace, 16_384, true)? != text || load(&marker, 0, true).is_err() {
        return Err("update records changed during analysis");
    }
    Ok(plan)
}

#[cfg(test)]
pub(crate) fn rehearsal_plan<'a>(name: &str, data: &'a [u8], body: &str) -> proto::Plan<'a> {
    if std::env::var_os("XPADZAP_REHEARSE_SAVED").is_some() {
        let plan = assess(&data_dir(), system_state(), name, data).expect("saved records did not match; no simulation");
        eprintln!("Rehearsal input: matching saved pre-data stop; no USB access");
        return plan;
    }
    use std::fs;
    let root = std::env::temp_dir().join(format!("xpad-rehearsal-{}", std::process::id()));
    let dir = root.join("data");
    let system = root.join("system");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&dir).unwrap();
    fs::create_dir(&system).unwrap();
    let trace = dir.join("xpadzap-trace-11000000000.txt");
    let marker = system.join(journal::STOP);
    let record = dir.join(journal::NAME);
    let model = known::model_for_pid(0x0b12).unwrap();
    let (img, stages) = eligible_plan(name, data, None).unwrap();
    let f = legacy_fault();
    let header = report_header(name, data, model, (img.vid, img.pid, 0x0509), &img, &stages, Some(&f));
    let text = trace_prefix("0.1.0", &header, &f.detail) + body;
    let j = json!({"state":"failed", "model":"MERL", "file":name, "started":1, "from":"5.9.2709", "to":"5.23.6",
        "trace":trace, "fault":f.json(), "error":f.detail});
    journal::write_private(&trace, &text).unwrap();
    journal::write_private(&record, &j.to_string()).unwrap();
    let check = || assess(&dir, &system, name, data);
    assert!(check().is_err());
    journal::write_private(&marker, "").unwrap();
    let plan = check().unwrap();
    assert_eq!(fs::read_to_string(&record).unwrap(), j.to_string());
    assert_eq!(fs::read_to_string(&trace).unwrap(), text);
    assert_eq!(fs::metadata(&marker).unwrap().len(), 0);
    for (key, value) in [("state", "running"), ("file", "different.bin"), ("trace", "../other"), ("model", "CRET")] {
        let mut bad = j.clone();
        bad[key] = json!(value);
        fs::write(&record, bad.to_string()).unwrap();
        assert!(check().is_err());
    }
    fs::write(&record, j.to_string()).unwrap();
    fs::write(&trace, text.replacen("XPadZap 0.1.0", "XPadZap 0.2.0", 1)).unwrap();
    assert_eq!(check().err(), Some("trace header mismatch"));
    fs::write(&trace, format!("{text} 50.000000 > 0c30000105\n")).unwrap();
    assert!(check().is_err());
    fs::remove_file(&trace).unwrap();
    std::os::unix::fs::symlink(&record, &trace).unwrap();
    assert!(check().is_err());
    fs::remove_dir_all(root).unwrap();
    plan
}

pub(crate) fn check(file: &str) -> i32 {
    let path = Path::new(file);
    let result = load(path, 16 * 1024 * 1024, false).and_then(|data| {
        let name = path.file_name().and_then(|s| s.to_str()).ok_or("invalid firmware filename")?;
        assess(&data_dir(), system_state(), name, &data).map(|_| ())
    });
    let mut report = json!({"offline":true, "write_authorized":false, "device_checked":false,
        "record_matches":result.is_ok(), "advice":"Preserve both records. This only describes the previous run; it cannot authorize recovery."});
    match result {
        Ok(()) => report["previous_run"] = json!({"model":"MERL", "begin_status":{"2":4,"4":3},
            "last_reported":{"2":"5.9.2709","4":"5.9.328","3":"0.0.0"}, "data_blocks_sent":0, "commit_requests":0}),
        Err(e) => report["error"] = json!(e),
    }
    line(report);
    i32::from(result.is_err())
}

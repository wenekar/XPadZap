//! Consume one recovery attempt without clearing, moving or replacing the earlier records.
use super::*;
use std::{fs::File, io, time::{Duration, SystemTime, UNIX_EPOCH}};

type Version = (u16, u16, u32);

// Both creates are exclusive. Failure or a power cut after the shared create
// must block another launch, even if the private report was never completed.
fn reserve(origin: Origin, shared: &File, private: &File, record: &Value) -> io::Result<Permit> {
    let stem = origin.stem();
    use std::os::fd::AsRawFd;
    let path = |d: &File| Path::new("/proc/self/fd").join(d.as_raw_fd().to_string());
    journal::write_private(&path(shared).join(format!("{stem}-used")), "")?;
    shared.sync_all()?;
    journal::write_private(&path(private).join(format!("{stem}-attempt.json")), &record.to_string())?;
    private.sync_all()?;
    Ok(Permit(origin))
}

fn commit_order(logs: &[Vec<proto::Op>], main_only: bool) -> bool {
    let mut seen = Vec::new();
    for session in logs {
        let mut begun = None;
        for op in session {
            match op {
                proto::Op::Begin { stage, .. } => {
                    if main_only && *stage != 2 { return false; }
                    begun = Some(*stage);
                }
                proto::Op::Commit => seen.push(begun.take()),
                _ => {}
            }
        }
    }
    if main_only { seen == [Some(2)] } else { seen == [Some(4), Some(3), Some(2)] }
}

pub(super) fn execute(origin: Origin, original: usb::Found, mut previous: usb::Found, legacy: &Value,
    plan: &proto::Plan<'_>, live: &[Version], name: &str, data: &[u8]) -> Result<i32, String> {
    let dir = data_dir();
    let system = system_state();
    let stem = origin.stem();
    let (shared, private) = journal::legacy_storage(&dir, system, origin).map_err(|_| "cannot reserve another recovery attempt")?;
    let (img, _) = eligible_plan(name, data, None)?;
    let model = known::model_for_pid(0x0b12).ok_or("missing model")?;
    let record = json!({"state":"reserved", "original_started":legacy["started"], "model":"MERL",
        "target":"5.23.6", "sha256":image::hex(&image::sha256(data)), "source":live,
        "started":SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| "invalid clock")?.as_secs()});
    if stop_requested() { return Err("stopped before reservation".into()); }
    let permit = reserve(origin, &shared, &private, &record).map_err(|_| "cannot durably reserve a single attempt; stop")?;
    // Recheck original evidence, serial history and presence of both new records at the write boundary.
    recovery::assess(&dir, system, name, data)?;
    bound(&previous, legacy)?;
    prefix::check(origin, &previous, legacy, name, data, plan)?;
    recovery::load(&system.join(format!("{stem}-used")), 0, true)?;
    if recovery::load(&dir.join(format!("{stem}-attempt.json")), 8192, true)? != record.to_string().as_bytes()
        || journal::read(&dir).as_ref() != Some(legacy) || stop_requested() {
        return Err("interrupted or changed after reservation; do not retry".into());
    }
    let mut disconnected = false;
    let open = WriteConnections { original: &original, prev: &mut previous, disconnected: &mut disconnected };
    let mut progress = |e| match e {
        proto::Event::Info(text) => line(json!({"event":"info","text":text})),
        proto::Event::Matched(stage) => line(json!({"event":"matched","stage":stage})),
        proto::Event::Block {stage, done, total} => line(json!({"event":"block","stage":stage,"done":done,"total":total})),
    };
    let update = proto::recovery::continue_once(permit, open, plan, live, &mut progress);
    let mut result = json!({"ok":false, "verified":false, "state":"failed", "retry":false});
    match update {
        Err(e) => {
            result["error"] = json!(e);
            if let Some(f) = proto::last_fault() { result["fault"] = f.json(); }
        }
        Ok(logs) => {
            result["sessions"] = json!(logs.len());
            result["data_blocks"] = json!(logs.iter().flatten().filter(|op| matches!(op, proto::Op::Data {..})).count());
            result["commits_acknowledged"] = json!(logs.iter().flatten().filter(|op| matches!(op, proto::Op::Commit)).count());
            let verification = (|| -> Result<(), String> {
                let after = link::wait_restart(&previous, Duration::from_secs(40), false, disconnected)?;
                check_write_return(&original, &after)?;
                let main = matches!(origin, Origin::MainOnly | Origin::TenBlocks);
                let read = read_current_layout(&after, plan, link::open_session, link::wait_restart, main.then_some(true))?;
                if let Ok(returned) = &read.returned { check_write_return(&original, returned)?; }
                result["parts"] = json!(read.probe.stages.iter().map(|s| json!({"stage":s.stage,"version":s.ver.map(v3)})).collect::<Vec<_>>());
                result["restored"] = json!(read.restored());
                verify_readback(&after, plan, "5.23", read).map_err(|(_,e)| e)?;
                if origin == Origin::TenBlocks {
                    if !proto::recovery::tail_committed(&logs) { return Err("unconfirmed stage 2 continuation".into()); }
                } else if !commit_order(&logs, main) { return Err("missing or unexpected commit sequence".into()); }
                Ok(())
            })();
            match verification {
                Ok(()) => {
                    result["state"] = json!("verified");
                    result["ok"] = json!(true);
                    result["verified"] = json!(true);
                }
                Err(e) => { result["state"] = json!("unverified"); result["error"] = json!(e); }
            }
        }
    }
    if let Some(error) = result["error"].as_str() {
        let fault = proto::last_fault();
        let header = report_header(name, data, model, (original.vid, original.pid, original.bcd), &img, plan, fault.as_ref());
        if let Some(path) = write_trace(&header, error) { result["trace"] = json!(path); }
    }
    journal::write_private(&dir.join(format!("{stem}-result.json")), &result.to_string())
        .and_then(|_| private.sync_all()).map_err(|_| "failed to save outcome; do not retry")?;
    let code = i32::from(result["ok"] != true);
    line(result);
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn attempt_is_consumed_even_if_private_record_fails() {
        let root = std::env::temp_dir().join(format!("legacy-once-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        for (origin, interrupted) in [(Origin::PreData,true),(Origin::PreData,false),(Origin::TwoBlocks,true),(Origin::TwoBlocks,false),(Origin::FiveBlocks,true),(Origin::FiveBlocks,false),(Origin::MainOnly,true),(Origin::MainOnly,false),(Origin::TenBlocks,true),(Origin::TenBlocks,false)] {
            let path = root.join(format!("{}-{interrupted}", origin.stem()));
            fs::create_dir(&path).unwrap();
            let dir = File::open(&path).unwrap();
            let old = path.join(journal::NAME);
            journal::write_private(&old, "previous").unwrap();
            let new = path.join(format!("{}-attempt.json", origin.stem()));
            if interrupted { journal::write_private(&new,"existing").unwrap(); }
            let record = json!({"state":"reserved"});
            assert_eq!(reserve(origin,&dir,&dir,&record).is_err(), interrupted);
            assert_eq!(fs::read_to_string(&old).unwrap(), "previous");
            if interrupted { assert_eq!(fs::read_to_string(&new).unwrap(), "existing"); }
            fs::remove_file(new).unwrap();
            assert!(reserve(origin,&dir,&dir,&record).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn exactly_three_ordered_commits_required() {
        use proto::Op::*;
        let session = |stage| vec![Begin {stage,addr:0,len:0,ver:(0,0,0)},Commit];
        assert!(commit_order(&[session(4),session(3),session(2)],false));
        assert!(!commit_order(&[session(4),session(3)],false));
        assert!(!commit_order(&[session(2),session(4),session(3)],false));
        assert!(!commit_order(&[session(4),session(3),vec![Commit]],false));
        assert!(commit_order(&[session(2)],true));
        assert!(!commit_order(&[session(4),session(3),session(2)],true));
        assert!(!commit_order(&[session(2),session(2)],true));
        assert!(!commit_order(&[vec![Commit]],true));
    }
}

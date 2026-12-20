//! Recognize two partial transfers, then the two committed applications.
//! Require each independent recording in order before a new reservation.
use super::*;

pub(super) fn check(origin: Origin, d: &usb::Found, first: &Value, name: &str, data: &[u8], plan: &proto::Plan<'_>) -> Result<i64,String> {
    if origin == Origin::PreData { return Ok(0); }
    let (start, end) = evidence(first, name, data, plan, Origin::PreData)?;
    history(d, start, end, 1)?;
    if matches!(origin, Origin::FiveBlocks | Origin::MainOnly | Origin::TenBlocks) {
        let (later, finish) = evidence(first, name, data, plan, Origin::TwoBlocks)?;
        if later <= end as u64 { return Err("overlapping partial transfer attempts".into()); }
        history(d, later, finish, 1)?;
        if matches!(origin, Origin::MainOnly | Origin::TenBlocks) {
            let (pair, final_time) = evidence(first, name, data, plan, Origin::FiveBlocks)?;
            if pair <= finish as u64 { return Err("overlapping pair attempt".into()); }
            history(d, pair, final_time, 3)?;
            if origin == Origin::TenBlocks {
                let (main, stopped) = evidence(first,name,data,plan,Origin::MainOnly)?;
                if main <= final_time as u64 { return Err("overlapping deferred main attempt".into()); }
                history(d,main,stopped,1)?;
                uninterrupted(d,main)?;
                return Ok(stopped);
            }
            return Ok(final_time);
        }
        return Ok(finish);
    }
    Ok(end)
}

// Unlike a cold restart, a continuation without BEGIN relies on the same
// physical enumeration. Reject even a reset that reused the address.
fn uninterrupted(d: &usb::Found, start:u64) -> Result<(),String> {
    let port = format!("{}-{}",d.bus,d.ports.iter().map(u8::to_string).collect::<Vec<_>>().join("."));
    let log = Command::new("/usr/bin/journalctl").env_clear().env("LANG","C")
        .args(["-k","-b","--no-pager","-o","cat","--since",&format!("@{}",start-1),"--grep",
            &format!("^usb {}: (USB disconnect|new .*USB device|reset |SerialNumber:)",port.replace('.',"\\."))])
        .output().map_err(|_|"missing USB continuity history")?;
    let text=std::str::from_utf8(&log.stdout).map_err(|_|"invalid USB history")?;
    let mut lines=text.lines();
    let expected=format!("usb {port}: new full-speed USB device number {} ",d.address);
    if !log.status.success() || !lines.next().is_some_and(|l|l.starts_with(&expected))
        || !lines.next().is_some_and(|l|matches_history(d,l,1)) || lines.next().is_some() {
        return Err("USB connection not continuous since stage 2 began".into());
    }
    Ok(())
}

fn evidence(first: &Value, name: &str, data: &[u8], plan: &proto::Plan<'_>, prior: Origin) -> Result<(u64,i64),String> {
    let dir = data_dir();
    let stem = prior.stem();
    let ten = prior == Origin::MainOnly;
    let pair = prior == Origin::FiveBlocks;
    let five = prior == Origin::TwoBlocks;
    let marker = system_state().join(format!("{stem}-used"));
    let attempt = dir.join(format!("{stem}-attempt.json"));
    let result = dir.join(format!("{stem}-result.json"));
    let saved = |p: &Path| -> Result<(Vec<u8>,Value),String> {
        let raw = recovery::load(p,8192,true)?;
        let v = serde_json::from_slice(&raw).map_err(|_| "unreadable partial transfer record")?;
        Ok((raw,v))
    };
    recovery::load(&marker,0,true)?;
    let (a, reserved) = saved(&attempt)?;
    let (r, report) = saved(&result)?;
    let start = reserved["started"].as_u64().filter(|&s| s>1 && s<i64::MAX as u64 - 180).ok_or("missing attempt time")?;
    let mtime = |p: &Path| fs::metadata(p).map(|m|m.mtime()).map_err(|_| "missing record time");
    let end = mtime(&result)?;
    if first["started"].as_u64().is_none_or(|s|s>=start) || mtime(&marker)? != start as i64
        || mtime(&attempt)? != start as i64 || !(start as i64..=start as i64 + if pair { 180 } else { 60 }).contains(&end) {
        return Err("inconsistent partial transfer timeline".into());
    }
    let source = if ten { [[5,9,2709],[5,23,330],[5,23,6]] } else { [[5,9,2709],[5,9,328],[0,0,0]] };
    let original = json!({"state":"reserved", "original_started":first["started"], "model":"MERL",
        "target":"5.23.6", "sha256":image::hex(&image::sha256(data)), "source":source, "started":start});
    if a != original.to_string().as_bytes() { return Err("different prior attempt".into()); }
    let trace = Path::new(report["trace"].as_str().ok_or("missing partial trace")?);
    let stamp = trace.file_name().and_then(|n|n.to_str())
        .and_then(|n|n.strip_prefix("xpadzap-trace-")).and_then(|n|n.strip_suffix(".txt"))
        .and_then(|n|n.parse::<u64>().ok()).ok_or("invalid partial trace name")?;
    if trace != dir.join(format!("xpadzap-trace-{stamp}.txt")) || stamp/1_000_000_000 != end as u64
        || mtime(trace)? != end { return Err("wrong partial trace path or time".into()); }
    let fault = if ten {
        proto::Fault { code:"bad-reply", detail:proto::recovery::TEN_STOP.into(),
            stage:Some(2), block_addr:Some(0x1000f000), status:None, state:proto::State::StagePartial }
    } else if pair {
        proto::Fault { code:"inconsistent-stages", detail:proto::recovery::MAIN_STOP.into(),
            stage:Some(2), block_addr:None, status:None, state:proto::State::EarlierStagesDone }
    } else {
        proto::Fault { code:"bad-reply", detail:"duplicate or out-of-order firmware reply".into(),
            stage:Some(4), block_addr:Some(if five { 0x1002b000 } else { 0x10028000 }), status:None, state:proto::State::StagePartial }
    };
    let expected = json!({"ok":false,"verified":false,"retry":false,"state":"failed","error":fault.detail,"fault":fault.json(),"trace":trace});
    if r != expected.to_string().as_bytes() { return Err("unexpected partial transfer result".into()); }
    let raw = recovery::load(trace,if pair { 2_400_000 } else if ten { 120_000 } else { 49152 },true)?;
    let (img,_) = eligible_plan(name,data,None)?;
    let model = known::model_for_pid(0x0b12).ok_or("unknown model")?;
    let header = report_header(name,data,model,(0x045e,0x0b12,if ten { 0x0517 } else { 0x0509 }),&img,plan,Some(&fault));
    let prefix = trace_prefix(&header,&fault.detail);
    let body = std::str::from_utf8(&raw).ok().and_then(|t|t.strip_prefix(&prefix)).ok_or("unexpected partial trace header")?;
    if ten {
        proto::recovery::replay_ten(plan,body).map_err(|_| "cannot confirm stage 2 partial transfer")?;
    } else if pair {
        proto::recovery::replay_pair(plan,body).map_err(|_| "could not replay both commits and the deferred main stop")?;
    } else if !proto::recovery::matches_prefix(plan,body,five) { return Err("cannot confirm prior transfers and absence of commit".into()); }
    Ok((start,end))
}

#[cfg(test)]
#[test]
fn check_saved_prefix() {
    if std::env::var_os("XPADZAP_REHEARSE_PREFIX").is_some() {
        crate::tests::isolated(&["recording"], |_| verify_saved_prefix());
    }
}

#[cfg(test)]
fn verify_saved_prefix() {
    let dir = data_dir();
    let first = journal::read(&dir).unwrap();
    let name = first["file"].as_str().unwrap();
    let data = fs::read(Path::new("/fw").join(name)).unwrap();
    let plan = recovery::assess(&dir, system_state(), name, &data).unwrap();
    evidence(&first,name,&data,&plan,Origin::PreData).unwrap();
    if std::env::var_os("XPADZAP_REHEARSE_FIVE").is_some() {
        evidence(&first,name,&data,&plan,Origin::TwoBlocks).unwrap();
    }
    if std::env::var_os("XPADZAP_REHEARSE_PAIR").is_some() {
        evidence(&first,name,&data,&plan,Origin::FiveBlocks).unwrap();
        let report: Value = serde_json::from_slice(&fs::read(dir.join("stage4-five-result.json")).unwrap()).unwrap();
        let trace = fs::read_to_string(report["trace"].as_str().unwrap()).unwrap();
        let body = format!("0.0 {}", &trace[trace.find("# connection 1 open").unwrap()..]);
        proto::recovery::replay_pair(&plan,&body).unwrap();
        for bad in [body.replacen("> 0cf0","> 0ce0",1),body.replace("020503\n","020509\n"),
                    body.replace("# STOPPED:","> 0c30010105"),body.replace("# confirmed block","# missing block")] {
            assert!(bad != body, "mutation did not change the recording");
            assert!(proto::recovery::replay_pair(&plan,&bad).is_err());
        }
    }
    if std::env::var_os("XPADZAP_REHEARSE_TEN").is_some() {
        evidence(&first,name,&data,&plan,Origin::MainOnly).unwrap();
        let report: Value = serde_json::from_slice(&fs::read(dir.join("stage2-only-result.json")).unwrap()).unwrap();
        let trace = fs::read_to_string(report["trace"].as_str().unwrap()).unwrap();
        let body = format!("0.0 {}", &trace[trace.find("# connection 1 open").unwrap()..]);
        proto::recovery::replay_ten(&plan,&body).unwrap();
        for bad in [body.replacen("> 0cf0","> 0ce0",1), body.replace("< 03203004","< 03202f04"),
                    body.replace("# STOPPED:","> 0c30010105"),body.replace("# confirmed block","# missing block")] {
            assert!(bad != body);
            assert!(proto::recovery::replay_ten(&plan,&bad).is_err());
        }
    }
    let result: Value = serde_json::from_slice(&fs::read(dir.join("legacy-1914-result.json")).unwrap()).unwrap();
    let text = fs::read_to_string(result["trace"].as_str().unwrap()).unwrap();
    let body = &text[text.find("# connection 1 open").unwrap()..];
    let mut body = format!("0.0 {body}");
    assert!(proto::recovery::matches_prefix(&plan,&body,false));
    assert!(!proto::recovery::matches_prefix(&plan,&body,true));
    for bad in [body.replace("< 0c3016020400","< 0c3016020409"),body.replace("< 03201504","< 03201404"),
        body.replacen("> 0cf0","> 0ce0",1),body.replace("# STOPPED","> 0c30010105\n5.0 # STOPPED")] {
        assert!(!proto::recovery::matches_prefix(&plan,&bad,false));
    }
    body.push_str("5.0 > 0c30010105\n");
    assert!(!proto::recovery::matches_prefix(&plan,&body,false));
}

//! One particular failed 1914 update, NOT a general retry policy. Linux same-boot
//! evidence is required in addition to the exact pre-DATA trace and a live probe.
use super::*;
use std::{fs, path::Path, process::Command, os::unix::fs::MetadataExt};

#[cfg(feature = "flash")]
mod attempt;
mod prefix;
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Origin { PreData, TwoBlocks, FiveBlocks, MainOnly, TenBlocks }
impl Origin {
    pub(super) fn stem(self) -> &'static str {
        match self { Self::PreData => "legacy-1914", Self::TwoBlocks => "stage4-prefix", Self::FiveBlocks => "stage4-five", Self::MainOnly => "stage2-only", Self::TenBlocks => "stage2-ten" }
    }
}
#[cfg(feature = "flash")]
pub(crate) struct Permit(Origin);
#[cfg(feature = "flash")]
impl Permit {
    pub(crate) fn mode(self) -> Origin { self.0 }
}

fn requested(action: &[&str]) -> Result<(Origin, bool), String> {
    match action {
        ["--inspect"] => Ok((Origin::PreData, false)),
        ["--inspect-after-two-blocks"] => Ok((Origin::TwoBlocks, false)),
        ["--inspect-after-five-blocks"] => Ok((Origin::FiveBlocks, false)),
        ["--inspect-deferred-main"] => Ok((Origin::MainOnly, false)),
        ["--check-stage2-prefix"] => Ok((Origin::TenBlocks,false)),
        #[cfg(feature = "flash")]
        ["--continue-stage-2-from-11-once", "--expect", "5.23.6", "--allow-unverified", "--experimental-series-1914"] => Ok((Origin::TenBlocks,true)),
        #[cfg(feature = "flash")]
        ["--finish-stage-2-once", "--expect", "5.23.6", "--allow-unverified", "--experimental-series-1914"] => Ok((Origin::MainOnly, true)),
        #[cfg(feature = "flash")]
        ["--attempt-once", "--expect", "5.23.6", "--allow-unverified", "--experimental-series-1914"] => Ok((Origin::PreData, true)),
        #[cfg(feature = "flash")]
        ["--verify-two-blocks-and-continue-once", "--expect", "5.23.6", "--allow-unverified", "--experimental-series-1914"] => Ok((Origin::TwoBlocks, true)),
        #[cfg(feature = "flash")]
        ["--verify-five-blocks-and-continue-once", "--expect", "5.23.6", "--allow-unverified", "--experimental-series-1914"] => Ok((Origin::FiveBlocks, true)),
        _ => Err("unsupported legacy mode or missing explicit opt-ins".into()),
    }
}

fn matches_history(d: &usb::Found, history: &str, count: usize) -> bool {
    let Ok(serial) = write_serial(d) else { return false; };
    if !matches!((d.vid, d.pid, d.bcd), (0x045e, 0x0b12, 0x0509 | 0x0517)) || serial.contains(['\r','\n']) { return false; }
    let prefix = format!("usb {}-{}: SerialNumber: ", d.bus,
        d.ports.iter().map(u8::to_string).collect::<Vec<_>>().join("."));
    let mut lines = history.lines();
    (0..count).all(|_| lines.next().and_then(|l| l.strip_prefix(&prefix)) == Some(serial)) && lines.next().is_none()
}

fn bound(d: &usb::Found, record: &Value) -> Result<(), String> {
    let start = record["started"].as_u64().filter(|&t| t > 1).ok_or("missing start time")?;
    let end = fs::metadata(data_dir().join(journal::NAME)).map_err(|_| "missing failed journal")?.mtime();
    let marker = fs::metadata(system_state().join(journal::STOP)).map_err(|_| "missing stop marker")?.mtime();
    if marker != start as i64 || end < marker || end - marker > 180 { return Err("inconsistent record times".into()); }
    history(d, start, end, 2)?;
    if !link::holders(d.bus, d.address).is_empty() { return Err("controller has a USB holder".into()); }
    Ok(())
}

fn history(d: &usb::Found, start: u64, end: i64, count: usize) -> Result<(),String> {
    // No serial is given to journalctl, sent on stdout or saved to disk.
    let h = Command::new("/usr/bin/journalctl").env_clear().env("LANG", "C")
        .args(["-k", "-b", "--no-pager", "-o", "cat", "--since", &format!("@{}", start - 1),
               "--until", &format!("@{}", end + 1), "--grep", "^usb [0-9.-]+: SerialNumber: "])
        .output().map_err(|_| "cannot verify kernel history")?;
    if !h.status.success() || !std::str::from_utf8(&h.stdout).is_ok_and(|text| matches_history(d, text, count)) {
        return Err("cannot bind prior enumeration history to this controller on this boot".into());
    }
    Ok(())
}

pub(crate) fn run(file: &str, selected: DeviceSelection, action: &[&str]) -> i32 {
    let result = (|| -> Result<i32, String> {
        let (origin, write) = requested(action)?;
        let ten = origin == Origin::TenBlocks;
        let path = Path::new(file);
        let name = path.file_name().and_then(|s| s.to_str()).ok_or("missing file name")?;
        let data = recovery::load(path, 16 * 1024 * 1024, false)?;
        let dir = data_dir();
        let system = system_state();
        let record = journal::read(&dir).ok_or("no unresolved update")?;
        let plan = recovery::assess(&dir, system, name, &data)?;
        journal::legacy_storage(&dir, system, origin).map_err(|_| "storage unavailable or prior attempt from this state")?;
        let devices = usb::list_xbox()?;
        let main = origin == Origin::MainOnly;
        let expected_bcd = if main || ten { 0x0517 } else { 0x0509 };
        if devices.len() != 1 || !selected.matches(&devices[0]) || selected.pid != 0x0b12 || selected.bcd != expected_bcd {
            return Err("expected only the selected Series enumeration and matching USB firmware".into());
        }
        let mut devices = usb::list_for_session()?;
        if devices.len() != 1 || !selected.matches(&devices[0]) { return Err("device selection changed".into()); }
        let original = devices.remove(0);
        bound(&original, &record)?;
        prefix::check(origin, &original, &record, name, &data, &plan)?;
        if write { check_series_options(&original, (5, 23, 6), true, false, false, true)?; }
        if ten {
            install_stop_handlers()?;
            let mut matched = 0;
            let mut handle = link::open_session(&original,false)?;
            let result = proto::recovery::read_ten(&mut handle,&plan,&mut matched);
            drop(handle);
            line(json!({"event":"prefix-check","matched":matched,"written":false,"reset_sent":false,"write_authorized":false}));
            let parts = result?;
            let mut current = usb::list_for_session()?;
            if current.len()!=1 || !selected.matches(&current[0]) { return Err("USB enumeration changed during read".into()); }
            let returned = current.remove(0);
            check_write_return(&original,&returned)?;
            let report: Vec<_> = parts.iter().map(|&(s,v,p)| json!({"stage":s,"version":v3(v),"layout":p.map(|(base,len)|format!("{base:#x}+{len:#x}"))})).collect();
            #[cfg(feature = "flash")]
            if write {
                line(json!({"event":"continuation-preflight","parts":report}));
                if matched != 10 || parts.as_slice() != [(2,(0,0,0),Some((0x10005000,0x22000))),
                    (4,(5,23,330),Some((0x10027000,0x7e000))), (3,(5,23,6),Some((0x10027000,0x7e000)))] {
                    return Err("not the exact ten-block stop".into());
                }
                let live: Vec<_> = parts.iter().map(|p|p.1).collect();
                return attempt::execute(origin,original,returned,&record,&plan,&live,name,&data);
            }
            line(json!({"ok":true,"inspection":true,"matched":matched,"parts":report,"written":false,"reset_sent":false,"write_authorized":false}));
            return Ok(0);
        }
        let (parts, returned) = if main {
            read_current_layout(&original, &plan, link::open_session, link::wait_restart, Some(false))?
                .checked_with(&original, &plan, |d, parts| {
                    let live: Vec<_> = parts.iter().map(|p| p.1).collect();
                    if d.bcd != 0x0517 || !proto::recovery::main_snapshot(&live) {
                        return Err("not the exact deferred main snapshot".into());
                    }
                    Ok(())
                })?
        } else { read_current(&original, &plan)?.checked(&original, &plan)? };
        check_write_return(&original, &returned)?;
        bound(&returned, &record)?;
        recovery::assess(&dir, system, name, &data)?;
        if journal::read(&dir).as_ref() != Some(&record) { return Err("journal changed during probe".into()); }
        let report: Vec<_> = parts.iter().map(|&(s,v)| json!({"stage":s,"version":v3(v)})).collect();
        if !write {
            line(json!({"ok":true,"inspection":true,"restored":true,"parts":report,"written":false}));
            return Ok(0);
        }
        #[cfg(feature = "flash")]
        {
            let live: Vec<_> = parts.iter().map(|p| p.1).collect();
            line(json!({"event":"legacy-preflight", "restored":true, "parts":report}));
            if !(if main { proto::recovery::main_snapshot(&live) } else { proto::recovery::legacy_snapshot(&live) }) {
                return Err("current versions differ from recorded stop".into());
            }
            attempt::execute(origin, original, returned, &record, &plan, &live, name, &data)
        }
        #[cfg(not(feature = "flash"))]
        Err("no write support".into())
    })();
    result.unwrap_or_else(|e| { line(json!({"ok":false,"error":e})); 1 })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_legacy_opt_ins_and_feature_required() {
        let args = ["--attempt-once", "--expect", "5.23.6", "--allow-unverified", "--experimental-series-1914"];
        assert_eq!(requested(&args).ok(), cfg!(feature = "flash").then_some((Origin::PreData,true)));
        let mut partial = args;
        partial[0] = "--verify-two-blocks-and-continue-once";
        assert_eq!(requested(&partial).ok(), cfg!(feature = "flash").then_some((Origin::TwoBlocks,true)));
        partial[0] = "--verify-five-blocks-and-continue-once";
        assert_eq!(requested(&partial).ok(), cfg!(feature = "flash").then_some((Origin::FiveBlocks,true)));
        partial[0] = "--finish-stage-2-once";
        assert_eq!(requested(&partial).ok(), cfg!(feature = "flash").then_some((Origin::MainOnly,true)));
        partial[0] = "--continue-stage-2-from-11-once";
        assert_eq!(requested(&partial).ok(), cfg!(feature = "flash").then_some((Origin::TenBlocks,true)));
        assert_eq!(requested(&["--check-stage2-prefix"]),Ok((Origin::TenBlocks,false)));
        assert_eq!(requested(&["--inspect-deferred-main"]), Ok((Origin::MainOnly,false)));
        assert_eq!(requested(&["--inspect"]), Ok((Origin::PreData,false)));
        assert_eq!(requested(&["--inspect-after-two-blocks"]), Ok((Origin::TwoBlocks,false)));
        assert_eq!(requested(&["--inspect-after-five-blocks"]), Ok((Origin::FiveBlocks,false)));
        for i in 0..args.len() {
            let mut bad = args;
            bad[i] = "--force";
            assert!(requested(&bad).is_err());
            assert!(requested(&args[..i]).is_err());
        }
    }
    #[test]
    fn both_kernel_serials_must_match_the_port_and_live_identity() {
        let mut d = usb::Found { bus: 1, address: 17, ports: vec![2], vid: 0x045e, pid: 0x0b12,
            bcd: 0x0509, product: None, serial: Some("test-a".into()), readable: true };
        let one = "usb 1-2: SerialNumber: test-a\n";
        let good = one.repeat(2);
        assert!(matches_history(&d, &good, 2));
        assert!(matches_history(&d, one, 1));
        assert!(!matches_history(&d, &good, 1));
        for bad in [one.to_string(), one.repeat(3), good.replacen("test-a", "test-b", 1),
                    good.replace("1-2", "1-3"), good.replace("test-a", "test-a1")] {
            assert!(!matches_history(&d, &bad, 2));
        }
        d.serial = None;
        assert!(!matches_history(&d, &good, 2));
    }
}

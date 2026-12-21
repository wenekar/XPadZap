//! JSON engine for the graphical app: the PyQt window calls these subcommands and reads the output.
//!   xpadzap status                 -> one JSON object (devices, offers, download state on disk)
//!   xpadzap download <file>        -> JSON lines: {"done":N,"total":N} ... then {"ok":true} or {"error":"..."}
//!   xpadzap manual <path.bin>      -> one JSON object (is this file usable for the connected controller)
//!   xpadzap refresh                -> asks Microsoft for the current firmware list (aka.ms link) and keeps a copy
//!   xpadzap flash <path.bin> --expect A.B.C [--allow-unverified] [--experimental-series-1914] [--dry-run]
//!                                  -> JSON lines (TEST BUILD ONLY, cargo feature "flash"): {"event":...} ... then {"ok":true} or {"error":"..."}
mod journal;
pub(crate) mod progress;
pub(crate) mod recovery;

use crate::{catalogue, image, known, link, proto, usb};
use crate::proto::stop_requested;
use serde_json::{json, Value};
use std::io::Read;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn fw_dir() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    let base = if cfg!(target_os = "macos") { format!("{home}/Library/Application Support/XPadZap") }
               else { std::env::var("XDG_DATA_HOME").ok().filter(|d| !d.trim().is_empty()).map(|d| format!("{d}/xpadzap")).unwrap_or_else(|| format!("{home}/.local/share/xpadzap")) };
    std::path::Path::new(&base).join("firmware")
}

fn file_state(name: &str) -> (bool, bool) {
    let p = fw_dir().join(name);
    match std::fs::read(&p) {
        Ok(d) => (true, image::expected_sha256_from_name(name).map_or(false, |w| w == image::sha256(&d))),
        Err(_) => (false, false),
    }
}

fn data_dir() -> std::path::PathBuf { fw_dir().parent().map(|p| p.to_path_buf()).unwrap_or_default() }
fn cache_path() -> std::path::PathBuf { data_dir().join("catalogue-cache.json") }

/// The last firmware list that came from Microsoft (when it was fetched, the list). Anything that does not pass
/// the same checks as a live list is ignored.
fn load_cache() -> Option<(u64, catalogue::Catalogue)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(cache_path()).ok()?).ok()?;
    let c: catalogue::Catalogue = serde_json::from_value(v.get("catalogue")?.clone()).ok()?;
    if !catalogue::base_ok(&c.p) { return None; }
    Some((v.get("fetched")?.as_u64()?, c))
}
fn save_cache(c: &catalogue::Catalogue) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0);
    let p = cache_path();
    if let Some(d) = p.parent() { let _ = std::fs::create_dir_all(d); }
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, json!({"fetched": now, "catalogue": c}).to_string()).is_ok() { let _ = std::fs::rename(&tmp, &p); }
}

#[derive(Clone)]
struct Offer { file: String, major: u16, minor: u16, build: u32, from_catalogue: bool }

/// Device-scoped candidates, not permission to write. The exact component
/// preflight is still required. Never auto-enrol a new Series image.
fn offers_for(pid: u16, cat: Option<&catalogue::Catalogue>) -> Vec<Offer> {
    let model = match known::model_for_pid(pid) { Some(m) if m.level != known::Level::Unsupported => m, _ => return vec![] };
    let listed = cat.map(|c| catalogue::for_model(c, model)).unwrap_or_default();
    let mut v: Vec<Offer> = model.fws.iter().map(|f| Offer { file: f.file.to_string(), major: f.major, minor: f.minor, build: f.build,
        from_catalogue: listed.iter().any(|(n, _)| n == f.file) }).collect();
    if pid == 0x0b12 {
        v.retain(|o| (o.major, o.minor, o.build) == (5, 23, 6));
        return v;
    }
    for (name, i) in &listed {
        if !v.iter().any(|o| &o.file == name) {
            v.push(Offer { file: name.clone(), major: i.major, minor: i.minor, build: i.build, from_catalogue: true });
        }
    }
    if !model.downgrade {
        let newest = v.iter().map(|o| (o.major, o.minor, o.build)).max();
        v.retain(|o| Some((o.major, o.minor, o.build)) == newest);
    }
    v
}

/// Apply the same membership, digest and layout checks to a local file as
/// to a download. A digest supplied by a filename alone isn't provenance.
fn eligible_image(name: &str, data: &[u8], cat: Option<&catalogue::Catalogue>) -> Result<image::Image, String> {
    if data.len() > 16 * 1024 * 1024 { return Err("firmware file is too large".into()); }
    let img = image::parse(data)?;
    if !offers_for(img.pid, cat).iter().any(|o| o.file == name) {
        return Err("this file is not an approved firmware candidate for the image's model".into());
    }
    if image::expected_sha256_from_name(name) != Some(image::sha256(data)) {
        return Err("the file does not match the approved checksum".into());
    }
    let problems = image::layout_problems(&img, name);
    if !problems.is_empty() { return Err(problems.join("; ")); }
    Ok(img)
}

/// Catalogue membership permits downloading, not a resetting check or write.
/// For One S, eligible_image checked the digest in the name; pin that name too.
fn eligible_plan<'a>(name: &str, data: &'a [u8], cat: Option<&catalogue::Catalogue>) -> Result<(image::Image, proto::Plan<'a>), String> {
    let img = eligible_image(name, data, cat)?;
    let stages = proto::plan(data)?;
    if img.pid == 0x02ea {
        let target = (img.major, img.minor, img.build);
        let pinned = known::model_for_pid(img.pid).is_some_and(|m| m.fws.iter().any(|f| {
            f.file == name && (f.major, f.minor, f.build) == target
        }));
        if !pinned || proto::known_one_s_target(&stages) != Some(target) {
            return Err("Only the built-in One S 3.1.1221 and 5.23.6 images and layouts are supported. Other files are for download and offline inspection only.".into());
        }
    }
    Ok((img, stages))
}

pub(crate) fn parse_version3(s: &str) -> Option<(u16, u16, u32)> {
    let mut it = s.split('.');
    let r = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    if it.next().is_some() { return None; }
    Some(r)
}

/// Asks Microsoft for the current list and keeps a copy for the offline case.
pub fn refresh() -> i32 {
    match catalogue::fetch_live() {
        Ok((_, c)) => { save_cache(&c); line(json!({"ok": true, "source": "live", "version": c.v, "files": catalogue::files(&c).len()})); 0 }
        Err(e) => { line(json!({"error": e, "source": if load_cache().is_some() { "cached" } else { "built-in" }})); 1 }
    }
}

pub fn capabilities() -> Value {
    // Protocol 2 adds bound Series 1914 confirmation and strict post-write verification.
    json!({"version": VERSION, "protocol": 2, "flash_enabled": cfg!(feature = "flash")})
}

pub fn status() -> Value {
    let cat = load_cache();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0);
    let cat_info = match &cat {
        Some((t, c)) => json!({"source": "microsoft", "version": c.v, "age_seconds": now.saturating_sub(*t), "files": catalogue::files(c).len()}),
        None => json!({"source": "built-in"}),
    };
    let (devs, err) = match usb::list_xbox() { Ok(v) => (v, String::new()), Err(e) => (vec![], e) };
    let out: Vec<Value> = devs.iter().map(|x| {
        let (cm, cn) = ((x.bcd >> 8) as u16, (x.bcd & 0xff) as u16);
        let model = known::model_for_pid(x.pid);
        let offers: Vec<Value> = offers_for(x.pid, cat.as_ref().map(|c| &c.1)).iter().map(|f| {
            let (have, ok) = file_state(&f.file);
            let dir = if (f.major, f.minor) > (cm, cn) { "upgrade" } else if (f.major, f.minor) < (cm, cn) { "downgrade" } else { "same" };
            json!({ "file": f.file, "version": format!("{}.{}.{}", f.major, f.minor, f.build), "direction": dir,
                    "downloaded": have && ok, "corrupt": have && !ok, "from_catalogue": f.from_catalogue })
        }).collect();
        json!({ "bus": x.bus, "address": x.address, "vid": format!("{:04x}", x.vid), "pid": format!("{:04x}", x.pid),
                "firmware": format!("{}.{}", cm, cn), "name": model.map(|m| m.name).unwrap_or("Xbox accessory (not recognised)"),
                "code": model.map(|m| m.code).unwrap_or(""),
                "level": match model.map(|m| m.level) { Some(known::Level::Verified) => "verified", Some(known::Level::Limited) => "limited", Some(known::Level::Unverified) => "unverified", _ => "unsupported" },
                "downgrade": model.map(|m| m.downgrade).unwrap_or(false),
                "readable": x.readable, "driver_missing": !crate::link::xbox_driver_present(), "offers": offers })
    }).collect();
    status_response(cat_info, out, err, journal_read())
}

fn status_response(catalogue: Value, devices: Vec<Value>, usb_error: String, interrupted: Option<Value>) -> Value {
    let mut status = capabilities();
    status["catalogue"] = catalogue;
    status["devices"] = Value::Array(devices);
    status["usb_error"] = Value::String(usb_error);
    status["interrupted"] = interrupted.unwrap_or(Value::Null);
    status["fw_dir"] = json!(fw_dir().to_string_lossy());
    status
}

// Errors are ignored on purpose: if the app window disappears, an update that has started must still finish cleanly.
fn line(v: Value) { use std::io::Write; let mut o = std::io::stdout().lock(); let _ = writeln!(o, "{v}"); let _ = o.flush(); }

fn system_state() -> &'static std::path::Path { std::path::Path::new(journal::SYSTEM) }
pub(crate) fn journal_read() -> Option<Value> { journal::interrupted(&data_dir(), system_state()) }

pub(crate) fn preflight_failure(reason: String) -> i32 {
    line(json!({"ok":false, "error":reason, "fault":{"code":"preflight-refused", "controller_state":"untouched", "detail":reason,
        "advice":format!("{reason} No firmware write started in this attempt. Stop and review the reported problem.")}}));
    1
}

/// Downloads one listed file, checks it against the hash in its name AND against the image layout rules, and only then saves it.
/// Only files that `offers_for` would offer for some supported model can be fetched.
fn download_verified(file: &str, mut progress: impl FnMut(usize, u64)) -> Result<usize, String> {
    let cat = load_cache().map(|c| c.1);
    let info = catalogue::parse_name(file).filter(|_| catalogue::file_name_ok(file)).ok_or("unknown file")?;
    if !offers_for(info.pid, cat.as_ref()).iter().any(|o| o.file == file) { return Err("unknown file".into()); }
    let base = cat.as_ref().map(|c| c.p.clone()).unwrap_or_else(|| known::BASE.to_string());
    if !catalogue::base_ok(&base) { return Err("untrusted download address".into()); }
    let url = format!("{}{}", base, file);
    let resp = ureq::get(&url).timeout(std::time::Duration::from_secs(300)).call().map_err(|e| format!("download failed: {}", catalogue::net_err_hint(&e)))?;
    if !catalogue::final_host_ok(resp.get_url()) { return Err("the download was redirected somewhere XPadZap does not trust".into()); }
    let total: u64 = resp.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut rd = resp.into_reader().take(16 * 1024 * 1024); let mut body = Vec::new(); let mut buf = [0u8; 32768];
    let mut last = 0usize;
    loop {
        match rd.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => { body.extend_from_slice(&buf[..n]); if body.len() - last >= 65536 { last = body.len(); progress(body.len(), total); } }
            Err(e) => return Err(format!("download interrupted: {e}")),
        }
    }
    eligible_image(file, &body, cat.as_ref()).map_err(|e| format!("download rejected: {e}"))?;
    proto::plan(&body)?;
    let dir = fw_dir();
    let tmp = dir.join(format!("{file}.part"));
    if std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&tmp, &body)).and_then(|_| std::fs::rename(&tmp, dir.join(file))).is_err() { let _ = std::fs::remove_file(&tmp); return Err("could not save the file".into()); }
    Ok(body.len())
}

pub fn download(file: &str) -> i32 {
    match download_verified(file, |done, total| line(json!({"done": done, "total": total}))) {
        Ok(n) => { line(json!({"done": n, "total": n})); line(json!({"ok": true})); 0 }
        Err(e) => { line(json!({"error": e})); 1 }
    }
}

fn inspect_manual(name: &str, data: &[u8], devs: &[usb::Found], cat: Option<&catalogue::Catalogue>) -> Value {
    let mut notes: Vec<String> = Vec::new();
    let mut ok = true;
    let mut stages = Vec::new();
    match eligible_plan(name, data, cat) {
        Ok((img, _)) => {
            notes.push("Approved file, checksum and layout. This is not a device preflight.".into());
            for s in &img.stages {
                // GUI consent compares the writable manifest, not the boot component.
                if matches!(img.pid, 0x02ea | 0x0b12) && s.critical() { continue; }
                stages.push(json!({ "stage": s.stage, "bytes": s.length, "addr": format!("0x{:08x}", s.flash_addr), "version": format!("{}.{}.{}", s.major, s.minor, s.build) }));
            }
            let target = format!("{:04x}:{:04x}", img.vid, img.pid);
            if !matches!(devs, [d] if d.vid == img.vid && d.pid == img.pid) {
                ok = false;
                notes.push(format!("Connect exactly one controller matching {target}."));
            }
            json!({ "ok": ok, "device": target, "version": format!("{}.{}.{}", img.major, img.minor, img.build), "stages": stages, "notes": notes })
        }
        Err(e) => { notes.push(format!("Firmware rejected: {e}")); json!({ "ok": false, "stages": stages, "notes": notes }) }
    }
}

pub fn manual(path: &str) -> i32 {
    let name = std::path::Path::new(path).file_name().and_then(|s| s.to_str()).unwrap_or("");
    let data = match std::fs::read(path) { Ok(d) => d, Err(e) => { line(json!({"ok":false,"notes":[format!("could not read the file: {e}")],"stages":[]})); return 1; } };
    if data.len() > 16 * 1024 * 1024 { line(json!({"ok":false,"notes":["that file is too large to be controller firmware"],"stages":[]})); return 1; }
    let devs = usb::list_xbox().unwrap_or_default();
    let cat = load_cache();
    line(inspect_manual(name, &data, &devs, cat.as_ref().map(|x| &x.1)));
    0
}

#[cfg(test)]
mod lifecycle;
#[cfg(all(test, target_os = "linux"))]
mod diagnostics;

type PartVersion = (u32, (u16, u16, u32));

// The CLI runs one operation per process. Arm once before the first claim,
// keeping the same handlers and sticky stop flag through all later sessions.
#[cfg(unix)]
fn install_stop_handlers() -> Result<(), String> {
    static INSTALLED: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    extern "C" fn on_stop(_: libc::c_int) {
        proto::STOP.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    INSTALLED.get_or_init(|| unsafe {
        let signals = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_stop as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        let failed = |e| format!("cannot protect controller restoration against interruption: {e}");
        if libc::sigemptyset(&mut action.sa_mask) != 0 { return Err(failed(std::io::Error::last_os_error())); }
        for sig in signals {
            if libc::sigaddset(&mut action.sa_mask, sig) != 0 { return Err(failed(std::io::Error::last_os_error())); }
        }
        let mask = |how| {
            let rc = libc::pthread_sigmask(how, &action.sa_mask, std::ptr::null_mut());
            if rc != 0 { return Err(failed(std::io::Error::from_raw_os_error(rc))); }
            Ok(())
        };
        mask(libc::SIG_BLOCK)?;
        for sig in signals {
            if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 { return Err(failed(std::io::Error::last_os_error())); }
        }
        // Deliver pending requests even if the caller inherited a blocked signal.
        mask(libc::SIG_UNBLOCK)
    }).clone()
}

/// Preserve the diagnostic replies even if reset or input restoration failed.
struct Readback {
    probe: proto::ProbeResult,
    reset: Result<(), String>,
    returned: Result<usb::Found, String>,
}

/// A firmware read ends with a checked reset on the *same handle*. Do not
/// reopen an arbitrary controller just to hand it back to the kernel.
fn read_current(d: &usb::Found, stages: &[proto::PlanStage]) -> Result<Readback, String> {
    read_current_with(d, stages, link::open_session, link::wait_restart)?.confirm_reset()
}

fn wait_input(d: &usb::Found, disconnected: bool,
    wait: impl FnOnce(&usb::Found, std::time::Duration, bool, bool) -> Result<usb::Found, String>,
) -> Result<usb::Found, String> {
    let cur = wait(d, std::time::Duration::from_secs(10), true, disconnected)?;
    if cur.bcd != d.bcd { return Err("the controller's USB firmware changed during the read-only check".into()); }
    Ok(cur)
}

fn read_current_with<L: proto::Link>(d: &usb::Found, stages: &[proto::PlanStage],
    open: impl FnOnce(&usb::Found, bool) -> Result<L, String>,
    wait: impl FnOnce(&usb::Found, std::time::Duration, bool, bool) -> Result<usb::Found, String>,
) -> Result<Readback, String> {
    read_current_layout(d, stages, open, wait, None)
}

fn read_current_layout<L: proto::Link>(d: &usb::Found, stages: &[proto::PlanStage],
    open: impl FnOnce(&usb::Found, bool) -> Result<L, String>,
    wait: impl FnOnce(&usb::Found, std::time::Duration, bool, bool) -> Result<usb::Found, String>,
    main_finished: Option<bool>,
) -> Result<Readback, String> {
    #[cfg(unix)]
    install_stop_handlers()?;
    if stop_requested() { return Err(proto::STOP_BEFORE_CLAIM.into()); }
    let mut l = open(d, false)?;
    let (mut probe, reset) = proto::probe_with_layout(&mut l, stages, true, Some((d.vid, d.pid)), &mut |_| {}, main_finished)?;
    drop(l);
    let returned = wait_input(d, matches!(reset, Ok(true)), wait);
    // A stop during the last query, reset, release or input wait must not
    // turn a successful restoration into permission to start an update.
    if stop_requested() && probe.error.is_none() {
        let mut reason = "read-only check stopped on request".to_string();
        if let Some(main) = probe.stages.iter().find(|s| s.stage == 2).and_then(|s| s.ver) {
            if let Err(e) = check_descriptor(d, &[(2, main)]) { reason.push_str(&format!("; {e}")); }
        }
        probe.error = Some(reason);
    }
    Ok(Readback { probe, reset: reset.map(|_| ()), returned })
}

impl Readback {
    fn restored(&self) -> bool { self.reset.is_ok() && self.returned.is_ok() }

    fn confirm_reset(self) -> Result<Self, String> {
        if let Err(e) = self.reset {
            let e = match self.probe.error { Some(prior) => format!("{prior}; {e}"), None => e };
            return Err(match self.returned {
                Ok(_) => format!("{e}; gamepad input reappeared, but the reset was not confirmed"),
                Err(r) => format!("{e}; restoration failed: {r}"),
            });
        }
        Ok(self)
    }

    fn parts(&self, d: &usb::Found, stages: &[proto::PlanStage]) -> Result<Vec<PartVersion>, String> {
        let res = &self.probe;
        if let Some(e) = &res.error { return Err(e.clone()); }
        let info = res.info.as_deref().ok_or("the controller did not answer")?;
        proto::check_info(info, Some((d.vid, d.pid))).map_err(|e| format!("the controller's identity reply is not as expected ({e})"))?;
        if stages.is_empty() || res.stages.len() != stages.len() { return Err("the controller answered only some of the questions".into()); }
        let mut parts = Vec::with_capacity(stages.len());
        for (s, plan) in res.stages.iter().zip(stages) {
            if s.stage != plan.stage { return Err(format!("the controller did not answer for stage {} in plan order", plan.stage)); }
            let v = s.ver.ok_or_else(|| format!("the controller's answer for part {} is not in a form XPadZap understands", s.stage))?;
            parts.push((s.stage, v));
        }
        Ok(parts)
    }

    fn checked(self, d: &usb::Found, stages: &[proto::PlanStage]) -> Result<(Vec<PartVersion>, usb::Found), String> {
        let read = self.confirm_reset()?;
        let parts = read.parts(d, stages).and_then(|parts| { check_descriptor(d, &parts)?; Ok(parts) }).map_err(|e| match &read.returned {
            Ok(_) => format!("the read-only check failed ({e}); gamepad input returned"),
            Err(r) => format!("the read-only check failed ({e}); restoration failed: {r}"),
        })?;
        Ok((parts, read.returned.map_err(|r| format!("restoration failed: {r}"))?))
    }
}

fn check_descriptor(d: &usb::Found, parts: &[PartVersion]) -> Result<(), String> {
    if !matches!(d.pid, 0x0b12 | 0x02ea) { return Ok(()); }
    let (_, main) = parts.iter().find(|(s, _)| *s == 2).ok_or("missing main component")?;
    proto::check_descriptor(d.bcd, *main)
}

fn usb_mismatch(seen: &str, expected: &str) -> Option<String> {
    (seen != expected).then(|| format!("the controller reported {seen} over USB after the restart, expected {expected}"))
}

fn verification_open_error(seen: &str, expected: &str, error: String) -> (Option<u32>, String) {
    let detail = match usb_mismatch(seen, expected) {
        Some(mismatch) => format!("{mismatch}; exact verification failed: {error}"),
        None => error,
    };
    (None, detail)
}

// COMMIT is logged only after acknowledgment and carries no stage number.
// Bind it to the last BEGIN on this handle, never across a reset or session.
fn check_series_commits(logs: &[Vec<proto::Op>]) -> Result<(), String> {
    let mut commits = Vec::new();
    for session in logs {
        let mut begun = None;
        for op in session {
            match op {
                proto::Op::Begin { stage, .. } => begun = Some(*stage),
                proto::Op::Commit => commits.push(begun.take()),
                proto::Op::Reset(_) => begun = None,
                _ => {}
            }
        }
    }
    if commits != [Some(4), Some(3), Some(2)] {
        return Err("Series 1914 requires exactly three acknowledged commits in order 4, 3, 2".into());
    }
    Ok(())
}

fn final_readback<L: proto::Link>(original: &usb::Found, after: &usb::Found, stages: &[proto::PlanStage],
    open: impl FnOnce(&usb::Found, bool) -> Result<L, String>,
    wait: impl FnOnce(&usb::Found, std::time::Duration, bool, bool) -> Result<usb::Found, String>,
) -> Result<Readback, String> {
    check_write_return(original, after)?;
    let main_finished = (original.pid == 0x0b12).then_some(true);
    read_current_layout(after, stages, open, |d, timeout, input, disconnected| {
        let returned = wait(d, timeout, input, disconnected)?;
        check_write_return(original, &returned)?;
        Ok(returned)
    }, main_finished)
}

fn verify_readback(d: &usb::Found, stages: &[proto::PlanStage], expected: &str, read: Readback) -> Result<(), (Option<u32>, String)> {
    // Report every observed mismatch independently of later read/cleanup
    // errors. Only checked() can establish a complete, restored read.
    let mut errors = Vec::new();
    let mut stage = None;
    for (s, reply) in stages.iter().zip(&read.probe.stages) {
        if let Some(v) = reply.ver.filter(|v| reply.stage == s.stage && *v != s.ver) {
            stage.get_or_insert(s.stage);
            errors.push(format!("stage {} reported {} after the restart, expected {}", s.stage, v3(v), v3(s.ver)));
        }
    }
    let seen = usb::bcd_version(d.bcd);
    errors.extend(usb_mismatch(&seen, expected));
    if let Err(e) = read.checked(d, stages) { errors.push(e); }
    if errors.is_empty() { Ok(()) } else { Err((stage, errors.join("; "))) }
}

fn v3(v: (u16, u16, u32)) -> String { format!("{}.{}.{}", v.0, v.1, v.2) }

/// The public, pre-claim enumeration from status. This is not a write confirmation.
#[derive(Clone, Copy)]
pub(crate) struct DeviceSelection {
    pub bus: u8, pub address: u8, pub pid: u16, pub bcd: u16,
}

impl DeviceSelection {
    pub fn parse(value: &str) -> Option<Self> {
        let fields: Vec<_> = value.split(':').collect();
        let [bus, address, "045e", pid, firmware] = fields.as_slice() else { return None; };
        let bus = bus.parse::<u8>().ok()?;
        let address = address.parse::<u8>().ok()?;
        let pid = u16::from_str_radix(pid, 16).ok()?;
        let (major, minor) = firmware.split_once('.')?;
        let bcd = u16::from_be_bytes([major.parse().ok()?, minor.parse().ok()?]);
        if bus == 0 || !(1..=127).contains(&address) || pid == 0
            || value != format!("{bus}:{address}:045e:{pid:04x}:{}", usb::bcd_version(bcd)) { return None; }
        Some(Self { bus, address, pid, bcd })
    }

    fn matches(self, d: &usb::Found) -> bool {
        (self.bus, self.address, 0x045e, self.pid, self.bcd) == (d.bus, d.address, d.vid, d.pid, d.bcd)
    }
}

#[cfg(test)]
mod selection;

/// Read-only: the exact firmware version of the one connected controller, read from the controller itself (the USB descriptor
/// only carries major.minor). Output: one JSON line {"ok":true,"version":"A.B.C","parts":[...],"unfinished":bool} or {"ok":false,"error":...}.
pub fn version(selection: Option<DeviceSelection>, for_confirmation: bool) -> i32 {
    let mut result = match usb::list_for_session() {
        Ok(devs) => version_result(&devs, selection, for_confirmation, read_current),
        Err(e) => json!({"ok":false, "error":format!("cannot access USB: {e}"), "restored":false}),
    };
    // Do not offer an install dialog if the protection directories aren't ready.
    // The writer independently rechecks before preflight and before BEGIN.
    check_confirmation_storage(&mut result, || journal::require_storage(&data_dir(), system_state()));
    let code = i32::from(result["ok"] != true);
    line(result);
    code
}

fn check_confirmation_storage(result: &mut Value, check: impl FnOnce() -> std::io::Result<()>) {
    if result.get("identity").is_some() && check().is_err() {
        result.as_object_mut().unwrap().remove("identity");
        result["protection_unavailable"] = json!(true);
    }
}

fn version_result(devs: &[usb::Found], selection: Option<DeviceSelection>, for_confirmation: bool,
    read: impl FnOnce(&usb::Found, &[proto::PlanStage]) -> Result<Readback, String>,
) -> Value {
    let fail = |m: String| json!({"ok": false, "error": m, "restored": false});
    let [d] = devs else { return fail(format!("exactly one controller must be connected (found {})", devs.len())); };
    if selection.is_some_and(|selected| !selected.matches(d)) {
        return fail("The selected USB controller changed before the firmware check. No check started.".into());
    }
    if for_confirmation && (selection.is_none() || !matches!(d.pid, 0x02ea | 0x0b12)) {
        return fail("Confirmation requires a selected Xbox One S or Series 1914 controller.".into());
    }
    if !d.readable { return fail("XPadZap is not allowed to open the controller (udev rule)".into()); }
    let model = match known::model_for_pid(d.pid) { Some(m) if m.level != known::Level::Unsupported => m, _ => return fail("this type of controller is not supported".into()) };
    let (bm, bn) = ((d.bcd >> 8) as u16, (d.bcd & 0xff) as u16);
    let plan: Vec<proto::PlanStage> = known::version_stages(model).iter().map(|s| proto::PlanStage { stage: *s, addr: 0, len: 0, ver: (bm, bn, 0), data: &[] }).collect();
    let read = match read(d, &plan) { Ok(r) => r, Err(e) => return fail(e) };
    let restored = read.restored();
    let wire_check = if for_confirmation && d.pid == 0x0b12 && d.bcd == 0x0509 {
        proto::series::check_confirmation(&read.probe)
    } else { Ok(()) };
    match read.checked(d, &plan) {
        Ok((v, returned)) => {
            if let Err(e) = wire_check { return json!({"ok":false, "error":e, "restored":restored}); }
            let main = v[0].1; // version_stages always asks for stage 2 first
            let unfinished = !known::components_complete(model, main, &v);
            let mut result = json!({"ok": true, "version": v3(main), "unfinished": unfinished, "code": model.code, "restored": true,
                        "bus":returned.bus,"address":returned.address,
                        "parts": v.iter().map(|(s, x)| json!({"stage": s, "version": v3(*x)})).collect::<Vec<_>>()});
            if for_confirmation && cfg!(feature = "flash") && !unfinished {
                if let Some(proof) = Confirmation::issue(d, &returned, main) {
                    result["identity"] = json!(proof);
                }
            }
            result
        }
        Err(e) => json!({"ok":false,"error":e,"restored":restored}),
    }
}

// A read-only session can follow a physical port without a serial. A write cannot.
fn write_serial(d: &usb::Found) -> Result<&str, &'static str> {
    if d.bus == 0 || !(1..=127).contains(&d.address) || d.ports.is_empty() || d.ports.contains(&0) {
        return Err("Firmware writes require a known physical USB port and address.");
    }
    d.serial.as_deref().filter(|s| d.readable && !s.trim().is_empty())
        .ok_or("Firmware writes require a stable, readable USB serial number.")
}

fn check_write_return(original: &usb::Found, returned: &usb::Found) -> Result<(), String> {
    if write_serial(original)? != write_serial(returned)? || original.ports != returned.ports
        || (original.vid, original.pid, original.bus) != (returned.vid, returned.pid, returned.bus) {
        return Err("The controller's identity or physical USB port changed after restart.".into());
    }
    Ok(())
}

/// Recheck the opt-in against the actual device, not just the file the CLI parsed.
fn check_series_options(d: &usb::Found, target: (u16, u16, u32), allow_unverified: bool, allow_downgrade: bool,
                        dry_run: bool, experimental_series_1914: bool) -> Result<(), String> {
    if !dry_run && (d.pid == 0x0b12) != experimental_series_1914 {
        return Err("--experimental-series-1914 is required for and limited to Series 1914 writes".into());
    }
    if d.pid == 0x0b12 && (!allow_unverified || allow_downgrade || target != (5, 23, 6)) {
        return Err("Series 1914 requires --allow-unverified and the pinned 5.23.6 release; downgrade overrides are not allowed".into());
    }
    if !dry_run {
        if !matches!((d.vid, d.pid), (0x045e, 0x02ea | 0x0b12)) {
            return Err("Firmware writes are disabled for this controller model.".into());
        }
        if d.pid == 0x0b12 && !matches!(d.bcd, 0x0509 | 0x0517) {
            return Err("Series writes require a supported 5.9 or 5.23 USB descriptor.".into());
        }
        write_serial(d)?;
    }
    Ok(())
}

/// Selection the GUI showed in its confirmation dialog. Recheck discovery
/// before claiming, then the exact source build before authorizing a write.
pub(crate) struct Confirmation {
    pub bus: u8, pub address: u8, pub pid: u16, pub source: (u16, u16, u32),
    proof: String,
}
impl Confirmation {
    fn supports_source(pid: u16, source: (u16, u16, u32)) -> bool {
        matches!((pid, source), (0x02ea, (3, 1, 1221) | (5, 23, 6)) | (0x0b12, (5, 9, 2709)))
    }

    // Fresh per check, never an identifier for status, logs, argv or the journal.
    // Bind the enumeration *after* the read reset, including the exact source.
    fn proof(d: &usb::Found, source: (u16, u16, u32), nonce: &str) -> Option<String> {
        use sha2::{Digest, Sha256};
        let serial = write_serial(d).ok()?;
        if d.vid != 0x045e || !Self::supports_source(d.pid, source) || proto::check_descriptor(d.bcd, source).is_err() {
            return None;
        }
        let mut hash = Sha256::new();
        hash.update(nonce.as_bytes());
        hash.update(d.vid.to_le_bytes());
        hash.update(d.pid.to_le_bytes());
        hash.update([d.bus, d.address]);
        hash.update(d.bcd.to_le_bytes());
        hash.update(source.2.to_le_bytes());
        hash.update((d.ports.len() as u32).to_le_bytes());
        hash.update(&d.ports);
        hash.update(serial.as_bytes());
        Some(format!("{nonce}{}", image::hex(&hash.finalize())))
    }

    fn issue(original: &usb::Found, returned: &usb::Found, source: (u16, u16, u32)) -> Option<String> {
        check_write_return(original, returned).ok()?;
        if original.bcd != returned.bcd || !Self::supports_source(returned.pid, source) { return None; }
        let mut nonce = [0u8; 16];
        std::fs::File::open("/dev/urandom").ok()?.read_exact(&mut nonce).ok()?;
        Self::proof(returned, source, &image::hex(&nonce))
    }

    pub(crate) fn from_input(bus: u8, address: u8, pid: u16, source: (u16, u16, u32), input: impl Read) -> Result<Self, &'static str> {
        if !Self::supports_source(pid, source) { return Err("unsupported confirmation source"); }
        let mut proof = String::new();
        // 16 nonce bytes + 32 digest bytes, lowercase hex, then EOF. Never echo input on error.
        if input.take(97).read_to_string(&mut proof).is_err() || proof.len() != 96
            || !proof.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
            return Err("missing or invalid device confirmation");
        }
        Ok(Self { bus, address, pid, source, proof })
    }

    fn matches(&self, d: &usb::Found) -> bool {
        (d.vid, d.pid, d.bus, d.address) == (0x045e, self.pid, self.bus, self.address)
            && Self::proof(d, self.source, &self.proof[..32]).as_ref() == Some(&self.proof)
    }
}

struct WriteConnections<'a> {
    original: &'a usb::Found,
    prev: &'a mut usb::Found,
    disconnected: &'a mut bool,
}

impl proto::UpdateConnections<link::UsbLink> for WriteConnections<'_> {
    fn open(&mut self, n: usize, defer_stop: bool) -> Result<link::UsbLink, String> {
        if n > 0 {
            line(progress::waiting());
            let gone = std::mem::take(self.disconnected);
            *self.prev = link::wait_restart(self.prev, std::time::Duration::from_secs(90), false, gone)?;
            check_write_return(self.original, self.prev)?;
        }
        line(progress::session(n));
        link::open_session(self.prev, defer_stop)
    }

    fn observed_disconnect(&mut self) { *self.disconnected = true; }

    fn wait_input(&mut self) -> Result<(), String> {
        wait_input(self.prev, *self.disconnected, link::wait_restart).map(|_| ())
    }
}

/// Writes a firmware file to the one connected controller. Only works in the test build (feature "flash").
/// `expect` = the version the person chose ("A.B.C"); the file must contain exactly that.
/// A dry run stops after the read-only check and restoration, without starting the update.
pub fn flash(path: &str, data: Vec<u8>, expect: &str, allow_unverified: bool, confirmation: Option<Confirmation>, dry_run: bool, experimental_series_1914: bool) -> i32 {
    let allow_downgrade = false;
    if !cfg!(feature = "flash") { line(json!({"error":"this build cannot write firmware"})); return 2; }
    let fail = preflight_failure;
    if journal_read().is_some() {
        return fail("An earlier update is unresolved. Preserve its journal and obtain a recovery assessment before another attempt.".into());
    }
    let want = match parse_version3(expect) { Some(v) => v, None => return fail("flash needs --expect A.B.C: the firmware version you chose, so a wrong file can never be written".into()) };
    let name = std::path::Path::new(path).file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
    // Every check below happens before anything is sent to the controller.
    let cat = load_cache().map(|c| c.1);
    let (img, stages) = match eligible_plan(&name, &data, cat.as_ref()) {
        Ok(plan) => plan, Err(e) => return fail(e),
    };
    let devs = match usb::list_for_session() { Ok(d) => d, Err(e) => return fail(format!("cannot access USB: {e}")) };
    if devs.len() != 1 { return fail(format!("exactly one controller must be connected (found {})", devs.len())); }
    let d = &devs[0];
    if !d.readable { return fail("XPadZap is not allowed to open the controller (udev rule)".into()); }
    if confirmation.as_ref().is_some_and(|approved| !approved.matches(d)) {
        return fail("The controller changed after confirmation.".into());
    }
    if let Err(e) = proto::check_one_s_start((d.vid, d.pid), d.bcd, confirmation.as_ref().map(|c| c.source)) {
        return fail(e.into());
    }
    if let Err(e) = check_series_options(d, want, allow_unverified, allow_downgrade, dry_run, experimental_series_1914) { return fail(e); }
    let model = match known::model_for_pid(d.pid) { Some(m) => m, None => return fail("this controller type is not known to XPadZap".into()) };
    match model.level {
        known::Level::Verified => (),
        known::Level::Unverified | known::Level::Limited if allow_unverified => (),
        known::Level::Unverified | known::Level::Limited => return fail("this controller model has limited or no hardware validation; it needs --allow-unverified".into()),
        known::Level::Unsupported => return fail("only controller models that XPadZap understands can be updated".into()),
    };
    if img.vid != d.vid || img.pid != d.pid { return fail("this firmware file is for a different controller".into()); }
    if (img.major, img.minor, img.build) != want {
        return fail(format!("the file contains {}.{}.{} but you chose {}.{}.{}; nothing was written", img.major, img.minor, img.build, want.0, want.1, want.2));
    }
    let (vid, pid) = (d.vid, d.pid);
    let count = stages.len();
    let to = format!("{}.{}.{}", img.major, img.minor, img.build);
    let target = (img.major, img.minor, img.build);
    if !dry_run {
        if let Err(e) = journal::require_storage(&data_dir(), system_state()) {
            return fail(format!("Persistent update protection unavailable: {e}. Check /var/lib/xpadzap and your data directory (README: Write protection). Never delete an existing record or run the updater as root."));
        }
    }
    // Approve a complete snapshot and the precise enumeration returned by its reset.
    // The rounded USB descriptor cannot substitute for a failed preflight or restoration.
    let (cur, mut prev) = match read_current(d, &stages).and_then(|r| r.checked(d, &stages)) {
        Ok(snapshot) => snapshot,
        Err(e) => return fail(format!("could not check what the controller is running, nothing was written: {e}")),
    };
    if !dry_run {
        if let Err(e) = check_write_return(d, &prev) { return fail(e); }
    }
    let main = cur.iter().find(|x| x.0 == 2).unwrap_or(&cur[0]).1;
    if confirmation.is_some_and(|approved| approved.source != main) {
        return fail("The controller's exact source firmware changed after confirmation.".into());
    }
    let from = v3(main);
    let versions: Vec<_> = cur.iter().map(|x| x.1).collect();
    if let Err(e) = proto::series::preflight((vid, pid), &stages, &versions) {
        return fail(format!("{e}; nothing was written"));
    }
    if stages.iter().map(|s| s.ver).eq(versions.iter().copied()) {
        line(json!({"event":"info","text":format!("The controller is already on {from}")}));
        line(json!({"ok": true, "unchanged": true, "version": from, "dry_run": dry_run, "restored": true}));
        return 0;
    }
    let dirn = if target > main { "upgrade" } else if target < main { "downgrade" } else { "same version, different components" };
    // Older firmware is refused for every model not shown to go back, whatever the app sent (the app does not offer it either).
    let newest = {
        let listed = offers_for(d.pid, cat.as_ref()).iter().map(|o| (o.major, o.minor, o.build)).max();
        listed.max(known::newest_builtin(model))
    };
    if known::downgrade_refused(model, dirn, allow_downgrade, target, newest) {
        return fail("going back to older firmware is not supported for this controller model; nothing was written".into());
    }
    line(progress::plan(model, &name, &data, &stages, &from, &to, dirn, dry_run));
    if dry_run {
        line(json!({"ok": true, "dry_run": true, "from": from, "to": to, "direction": dirn, "restored": true}));
        return 0;
    }

    // The handlers armed before preflight stay active. Check again before
    // creating the durable record; later stops use the protocol's stage boundaries.
    if stop_requested() { return fail("stopped on request before the update".into()); }
    let record = json!({"state":"running", "from":from, "to":to, "file":name, "model":model.code,
        "started": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0)});
    if let Err(e) = journal::begin_update(&data_dir(), system_state(), &record) {
        return fail(format!("Cannot create a durable update record: {e}"));
    }

    let mut disconnected = false;
    let open = WriteConnections { original: d, prev: &mut prev, disconnected: &mut disconnected };
    let mut on = |e| line(progress::event(&stages, e));
    let update = if pid == 0x0b12 {
        proto::run_update_approved(open, &stages, Some((vid, pid)), &versions, &mut on)
    } else {
        proto::run_update_checked(open, &stages, (vid, pid), &versions, &mut on)
    };
    match update {
        Ok(logs) => {
            // Query the exact components again *after* the update's last reset,
            // then require another fresh enumeration with working input after that read.
            let totals = progress::Totals::from_logs(&logs);
            let commits_acknowledged = totals.commits_acknowledged;
            let expected = format!("{}.{}", img.major, img.minor);
            let mut seen = "unknown".to_string();
            let mut restored = false;
            let mut parts = Vec::new();
            let commits = if pid == 0x0b12 { check_series_commits(&logs) } else { Ok(()) };
            let verified = commits.and_then(|()| link::wait_restart(&prev, std::time::Duration::from_secs(40), false, disconnected))
                .map_err(|e| (None, e)).and_then(|after| {
                    seen = usb::bcd_version(after.bcd);
                    let read = final_readback(d, &after, &stages, link::open_session, link::wait_restart)
                        .map_err(|e| verification_open_error(&seen, &expected, e))?;
                    restored = read.restored();
                    parts = read.probe.stages.iter().map(|s| json!({"stage":s.stage,"version":s.ver.map(v3)})).collect();
                    verify_readback(&after, &stages, &expected, read)
                });
            line(totals.verify(count, &seen, &expected, parts, verified.is_ok(), restored));
            if let Err((stage, msg)) = verified {
                let state = if commits_acknowledged > 0 { proto::State::StageCommitted } else if totals.data_blocks > 0 { proto::State::StagePartial }
                            else if logs.iter().flatten().any(|op| matches!(op, proto::Op::Begin { .. })) { proto::State::StageBegun }
                            else { proto::State::Untouched };
                let f = proto::Fault { code: "verify-failed", detail: msg.clone(), stage, block_addr: None, status: None, state };
                let header = report_header(&name, &data, model, (d.vid, d.pid, d.bcd), &img, &stages, Some(&f));
                let mut j = journal_read().unwrap_or(json!({}));
                if let Some(p) = write_trace(&header, &msg) {
                    j["trace"] = json!(p);
                    line(json!({"event":"trace","path":p}));
                }
                line(json!({"event":"fault","fault":f.json()}));
                j["state"] = json!("unverified"); j["error"] = json!(msg); j["fault"] = f.json();
                let saved = save_failure(&j);
                line(json!({"error":msg,"verified":false,"restored":restored,"fault":f.json(),
                    "commits_acknowledged":commits_acknowledged,"record_saved":saved}));
                return 1;
            }
            if let Err(e) = journal::finish_update(&data_dir(), system_state()) {
                line(json!({"error":format!("Verification passed, but the update record could not be cleared: {e}. Do not retry."),"verified":true,"restored":true}));
                return 1;
            }
            line(totals.success(&to));
            0
        }
        Err(e) => {
            let fault = proto::last_fault();
            let mut j = journal_read().unwrap_or(json!({}));
            j["state"] = json!("failed"); j["error"] = json!(e.clone());
            if let Some(f) = &fault { j["fault"] = f.json(); }
            let header = report_header(&name, &data, model, (d.vid, d.pid, d.bcd), &img, &stages, fault.as_ref());
            if let Some(p) = write_trace(&header, &e) {
                j["trace"] = json!(p.clone());
                line(json!({"event":"trace","path":p}));
            }
            let saved = save_failure(&j);
            line(json!({"error":e, "fault":fault.as_ref().map(|f| f.json()), "record_saved":saved,
                "advice":fault.as_ref().map(|f| f.advice())}));
            1
        }
    }
}

fn save_failure(record: &Value) -> bool {
    if let Err(e) = journal::record_failure(&data_dir(), record) {
        line(json!({"event":"info", "text":format!("Could not save failure details: {e}. Do not retry.")}));
        return false;
    }
    true
}

/// The top of a trace file: everything a bug report needs besides the packets (what was being written, to which model, and why it stopped).
/// Contains no personal data: no serial number, no user name, no paths other than the firmware file's name.
fn report_header(name: &str, data: &[u8], model: &known::Model, (vid, pid, bcd): (u16, u16, u16), img: &image::Image, stages: &[proto::PlanStage], fault: Option<&proto::Fault>) -> String {
    let mut h = format!("# file: {name}\n# image sha256: {}\n# model: {} ({}) {:04x}:{:04x}, USB-reported firmware {}\n# update: {} -> {}.{}.{}, platform {}\n",
        image::hex(&image::sha256(data)), model.name, model.code, vid, pid, usb::bcd_version(bcd), usb::bcd_version(bcd), img.major, img.minor, img.build, std::env::consts::OS);
    for s in stages { h.push_str(&format!("# plan: stage {} addr 0x{:08x} {} bytes version {}.{}.{}\n", s.stage, s.addr, s.len, s.ver.0, s.ver.1, s.ver.2)); }
    if let Some(f) = fault {
        h.push_str(&format!("# fault: {} (stage {:?}, block {:?}, status {:?})\n# controller state: {}\n# advice: {}\n", f.code, f.stage, f.block_addr.map(|a| format!("0x{a:08x}")), f.status, f.state.text(), f.advice()));
    }
    h
}

/// Saves every packet of the failed update to a text file next to the journal, so what happened can be compared with the
/// official app's traffic. Returns the file's path, or None if it could not be written.
fn trace_prefix(version: &str, header: &str, error: &str) -> String {
    format!("# XPadZap {version} packet trace\n{header}# error: {error}\n# '>' host to controller, '<' controller to host, '#' note; time in seconds since the update started\n")
}

fn write_trace(header: &str, error: &str) -> Option<String> {
    let mut text = trace_prefix(VERSION, header, error);
    text.push_str(&proto::trace_text());
    save_diagnostic("xpadzap-trace", &text)
}

fn save_diagnostic(stem: &str, text: &str) -> Option<String> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    let path = dir.join(format!("{stem}-{stamp}.txt"));
    journal::write_private(&path, text).ok()?;
    Some(path.to_string_lossy().into_owned())
}

/// Read-only check of the one connected controller: asks it what firmware each part is running and compares that with
/// the firmware file for its model. Writes no firmware; restarts the controller to return it to the driver.
/// Output: JSON lines ({"event":...}), then {"ok":true,...} or {"error":"..."}.
pub fn probe(path: Option<&str>) -> i32 {
    let fail = |m: String| { line(json!({"error": m, "restored": false})); 1 };
    let devs = match usb::list_for_session() { Ok(d) => d, Err(e) => return fail(format!("cannot access USB: {e}")) };
    if devs.len() != 1 { return fail(format!("exactly one controller must be connected (found {})", devs.len())); }
    let d = &devs[0];
    if !d.readable { return fail("XPadZap is not allowed to open the controller (udev rule)".into()); }
    let model = match known::model_for_pid(d.pid) { Some(m) if m.level != known::Level::Unsupported => m, _ => return fail("this type of controller is not supported by the firmware probe yet".into()) };
    // which image to compare against: the one given, or the newest known file for this model (downloaded first if needed)
    let (name, data) = match path {
        Some(p) => {
            let data = match std::fs::read(p) { Ok(x) => x, Err(e) => return fail(format!("could not read the file: {e}")) };
            (std::path::Path::new(p).file_name().and_then(|s| s.to_str()).unwrap_or("").to_string(), data)
        }
        None => {
            let cat = load_cache().map(|c| c.1);
            let offers = offers_for(d.pid, cat.as_ref());
            let newest = match offers.iter().max_by_key(|f| (f.major, f.minor, f.build)) { Some(f) => f.clone(), None => return fail("no firmware file is known for this model".into()) };
            if !file_state(&newest.file).1 {
                line(json!({"event":"downloading","file":newest.file}));
                if let Err(e) = download_verified(&newest.file, |_, _| {}) { return fail(e); }
            }
            match std::fs::read(fw_dir().join(&newest.file)) { Ok(x) => (newest.file.clone(), x), Err(e) => return fail(format!("could not read the file: {e}")) }
        }
    };
    let cat = load_cache();
    let (img, stages) = match eligible_plan(&name, &data, cat.as_ref().map(|x| &x.1)) {
        Ok(plan) => plan, Err(e) => return fail(e),
    };
    if img.vid != d.vid || img.pid != d.pid { return fail("that firmware file is for a different controller".into()); }
    line(json!({"event":"start","code":model.code,"name":model.name,"level":match model.level { known::Level::Verified => "verified", known::Level::Limited => "limited", _ => "unverified" },
                "usb_firmware":usb::bcd_version(d.bcd),"image":format!("{}.{}.{}", img.major, img.minor, img.build)}));
    let read = match read_current(d, &stages) { Ok(r) => r, Err(e) => return fail(e) };
    let restored = read.restored();
    let res = &read.probe;

    // ---- what it means, in plain words ----
    let mut report = String::new();
    let mut put = |t: String| { report.push_str(&t); report.push('\n'); };
    put(format!("XPadZap firmware probe (USB restart)   {}", model.name));
    put(format!("USB id {:04x}:{:04x}   USB firmware {}   firmware file {} ({})", d.vid, d.pid, usb::bcd_version(d.bcd), name, image::hex(&image::sha256(&data))[..16].to_string()));
    match &res.info { Some(r) => put(format!("info reply   {}", image::hex(r))), None => put("info reply   (none)".into()) }
    let mut answered = 0; let mut same = 0;
    let mut rows = Vec::new();
    for s in &res.stages {
        answered += 1;
        let (shown, ok) = match s.ver { Some(v) => (v3(v), true), None => ("(not understood)".to_string(), false) };
        let want = format!("{}.{}.{}", s.expected.0, s.expected.1, s.expected.2);
        let is_same = ok && s.ver == Some(s.expected);
        if is_same { same += 1; }
        put(format!("stage {}   controller {:<14} file {:<12} {}   raw {}", s.stage, shown, want, if is_same { "same" } else { "different" }, image::hex(&s.raw)));
        rows.push(json!({"stage": s.stage, "controller": shown, "file": want, "same": is_same, "understood": ok, "raw": image::hex(&s.raw)}));
    }
    if let Some(e) = &res.error { put(format!("stopped: {e}")); }
    if let Err(e) = &read.returned { put(format!("restoration failed: {e}")); }
    let total = stages.len();
    // The read-only exchange cannot establish whether begin, commit or recovery will work.
    let (verdict, text) = if restored && res.error.is_none() && (res.info.is_none() || answered == 0) {
        ("silent", "The controller did not answer the firmware questions. No firmware was written.".to_string())
    } else if let Err(reason) = read.checked(d, &stages).and_then(|(parts, _)| {
        let versions: Vec<_> = parts.iter().map(|x| x.1).collect();
        proto::series::preflight((d.vid, d.pid), &stages, &versions).map_err(String::from)
    }) {
        ("unfamiliar", format!("{reason}. Do not update. Nothing was written."))
    } else if same == total {
        ("same_current", "All reported part versions already match. No firmware was written.".into())
    } else {
        ("same_different", "Identity and component queries succeeded. Versions differ. This does not test whether writes or recovery will work.".into())
    };
    put(String::new());
    put(text.clone());
    let report_path = save_diagnostic(&format!("firmware-probe-{}", model.code.to_lowercase()), &report).unwrap_or_default();
    let ok = matches!(verdict, "same_current" | "same_different");
    line(json!({"ok": ok, "restored": restored, "verdict": verdict, "text": text, "stages": rows, "answered": answered, "total": total, "same": same,
                "report": report, "report_path": report_path}));
    if ok { 0 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;
    const REAL: &str = include_str!("../tests/golden/catalogue.json");
    fn cat() -> catalogue::Catalogue { catalogue::parse(REAL).unwrap() }
    #[test]
    fn status_and_capabilities_report_the_same_engine_protocol() {
        let status = status_response(json!({"source": "built-in"}), vec![], String::new(), None);
        assert_eq!(status.get("interrupted"), Some(&Value::Null));
        assert_eq!(capabilities().as_object().unwrap().len(), 3);
        assert_eq!(status.as_object().unwrap().len(), 8);
        for response in [capabilities(), status] {
            assert_eq!(response["version"], env!("CARGO_PKG_VERSION"));
            assert_eq!(response["protocol"].as_u64(), Some(2));
            assert_eq!(response["flash_enabled"], cfg!(feature = "flash"));
        }
    }
    #[test]
    fn series_offers_only_its_approved_release() {
        let o = offers_for(0x0b12, Some(&cat()));
        let v: Vec<(u16, u16, u32)> = o.iter().map(|x| (x.major, x.minor, x.build)).collect();
        assert_eq!(v, [(5, 23, 6)]);
        assert!(o[0].from_catalogue);
        let offline = offers_for(0x0b12, None);
        assert_eq!(offline.len(), 1);
        assert_eq!(offline[0].file, o[0].file);
    }
    #[test]
    fn works_offline_with_the_built_in_list() {
        let o = offers_for(0x02ea, None);
        assert!(o.iter().any(|x| (x.major, x.minor, x.build) == (3, 1, 1221)) && o.iter().all(|x| !x.from_catalogue));
    }
    #[test]
    fn unknown_and_unsupported_models_get_nothing() {
        assert!(offers_for(0x1234, Some(&cat())).is_empty());
        assert!(offers_for(0x0b1a, Some(&cat())).is_empty());  // DURA: different flash layout
        assert!(offers_for(0x0b17, Some(&cat())).is_empty());
    }
    #[test]
    fn catalogue_cannot_enrol_a_new_experimental_target() {
        let mut c = cat();
        c.d.push(catalogue::Device { name: "merl".into(), id: "045E_0B12".into(), req: None,
            f: vec![catalogue::File { kind: Some("beta".into()), p: "MERL_045E_0B12_v_5_24_4_0_h_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=.bin".into() }] });
        let o = offers_for(0x0b12, Some(&c));
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].file, known::model_for_pid(0x0b12).unwrap().fws[0].file);
        c.d.push(catalogue::Device { name: "cret".into(), id: "045E_02EA".into(), req: None,
            f: vec![catalogue::File { kind: None, p: "CRET_045E_02EA_v_5_24_4_0_h_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=.bin".into() }] });
        assert!(offers_for(0x02ea, Some(&c)).iter().any(|x| (x.major, x.minor, x.build) == (5, 24, 4) && x.from_catalogue));
    }
    #[test]
    fn hostile_catalogue_entries_are_ignored() {
        let mut c = cat();
        c.d.push(catalogue::Device { name: "x".into(), id: "045E_0B12".into(), req: None, f: vec![
            catalogue::File { kind: None, p: "../../.bashrc".into() },
            catalogue::File { kind: None, p: "MERL_045E_0B12_v_9_9_9_0_h_x/../../y=.bin".into() },
            catalogue::File { kind: None, p: "MERL_045E_0B12_v_9_9_9_0_h_AAAA.sh".into() } ] });
        let o = offers_for(0x0b12, Some(&c));
        assert!(o.iter().all(|x| x.major != 9), "{:?}", o.iter().map(|x| &x.file).collect::<Vec<_>>());
    }
    #[test]
    #[ignore = "requires MERL 5.23.6 in XPADZAP_FW_DIR"]
    fn local_candidate_requires_the_same_pinned_name_and_bytes_as_download() {
        let name = known::model_for_pid(0x0b12).unwrap().fws[0].file;
        let dir = std::env::var_os("XPADZAP_FW_DIR").unwrap();
        let mut bytes = std::fs::read(std::path::Path::new(&dir).join(name)).unwrap();
        let c = cat();
        for source in [None, Some(&c)] {
            assert!(eligible_image(name, &bytes, source).is_ok());
            assert!(eligible_image(&name.replace("MERL", "OTHER"), &bytes, source).is_err());
            assert!(eligible_image("unnamed.bin", &bytes, source).is_err());
        }
        bytes[256] ^= 1;
        assert!(eligible_image(name, &bytes, Some(&c)).is_err());
    }
    #[test]
    fn version_argument() {
        assert_eq!(parse_version3("5.13.3146"), Some((5, 13, 3146)));
        assert_eq!(parse_version3("5.13"), None);
        assert_eq!(parse_version3("5.13.3146.0"), None);
        assert_eq!(parse_version3("x.1.2"), None);
    }
}

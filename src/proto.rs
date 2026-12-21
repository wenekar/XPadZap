//! Host side of the firmware update, decoded from USB captures of the Xbox Accessories app
//! (CRET / Xbox One S controller, 5.23.6 <-> 3.1.1221, both directions, 10 sessions).
//! Nothing in here talks to real hardware: it works against the `Link` trait, so it can be replayed
//! against a simulated controller (see the tests) before any USB write is ever enabled.
//!
//! Message layout (all little endian):
//!   firmware command  0c 30 <seq> <len> <payload>        host -> device, device answers the same way
//!     payload 00                       info request          (every checked session)
//!     payload 01 <stage u32>           query stage version   -> 01 00 <stage> <major u16> <minor u16> <build u32>
//!     payload 02 <stage> <addr> <len> <ver 8 bytes>   begin stage -> 02 <status>  (00 ok, 03 "reboot first")
//!     payload 03 <addr u32> <0x1000>   block begin           -> 03 00 <SHA-1 of the 4 KB the device holds there>
//!     data message (4104 bytes: u32 4 (constant), addr u32, 4096 data) chunked by gip.rs, then 04 00 from the device
//!     payload 05                       commit                -> 05 03
//!   05 20 <seq> 01 00 power on, 05 20 <seq> 01 07 reset (device re-enumerates on USB)
//!   0d 20 <seq> 05 00 <microseconds u32> host clock, about every 500 ms while data is flowing
//!   01 20 <dev seq> 09 00 0c 20 <len u16> 00 00 00 00   ack for every device message
//! Every message of a session takes the next number of one 8-bit host counter.

pub(crate) mod series;
pub(crate) mod recovery;

use crate::{gip, image};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use std::fmt;
use std::time::{Duration, Instant};

/// Graceful termination request. Defer through the active stage and a pending
/// shared 4→3 pair. A transport or verification fault always takes priority.
pub static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(crate) fn stop_requested() -> bool { STOP.load(std::sync::atomic::Ordering::SeqCst) }
pub(crate) const STOP_BEFORE_CLAIM: &str = "stopped before claiming the controller";

// Only this explicit device-loss result is expected during post-reset linger.
pub(crate) const DISCONNECTED: &str = "USB device disconnected";

pub trait Link {
    /// USB firmware descriptor of this handle's checked enumeration, not the previous session.
    fn usb_bcd(&self) -> Option<u16> { None }
    fn send(&mut self, pkt: &[u8]) -> Result<(), String>;
    /// One packet from the device, or None if nothing arrived within `timeout`.
    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String>;
    /// True for a real controller: enables the short real-world pauses seen in the captures (the simulator skips them).
    fn real_time(&self) -> bool { false }
}


// ---- packet trace: every packet of an update, kept in memory and written to a file when an update fails ----
const TRACE_CAP: usize = 80_000;
static TRACE: std::sync::Mutex<Vec<(u64, u8, Vec<u8>)>> = std::sync::Mutex::new(Vec::new());
static TRACE_T0: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
static TRACE_NOTES: std::sync::Mutex<Vec<(u64, String)>> = std::sync::Mutex::new(Vec::new());

fn trace_us() -> u64 {
    let mut t = TRACE_T0.lock().unwrap_or_else(|e| e.into_inner());
    let t0 = *t.get_or_insert_with(Instant::now);
    t0.elapsed().as_micros() as u64
}
/// Start a new trace (called at the start of an update).
pub fn trace_reset() {
    *TRACE_T0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    TRACE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    TRACE_NOTES.lock().unwrap_or_else(|e| e.into_inner()).clear();
}
pub fn trace_note(text: &str) {
    let us = trace_us();
    TRACE_NOTES.lock().unwrap_or_else(|e| e.into_inner()).push((us, text.to_string()));
}
fn trace_pkt(dir: u8, p: &[u8]) {
    let us = trace_us();
    let mut t = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    if t.len() >= TRACE_CAP { t.drain(0..TRACE_CAP / 4); }
    t.push((us, dir, p.to_vec()));
}
/// The trace as text: one line per packet, `<seconds> > <hex>` host to device and `<seconds> < <hex>` device to host,
/// with notes (connection starts, errors) in between.
pub fn trace_text() -> String {
    let t = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    let n = TRACE_NOTES.lock().unwrap_or_else(|e| e.into_inner());
    let mut rows: Vec<(u64, String)> = Vec::with_capacity(t.len() + n.len());
    for (us, d, p) in t.iter() { rows.push((*us, format!("{:10.6} {} {}", *us as f64 / 1e6, if *d == b'S' { '>' } else { '<' }, image::hex(p)))); }
    for (us, s) in n.iter() { rows.push((*us, format!("{:10.6} # {}", *us as f64 / 1e6, s))); }
    rows.sort_by_key(|r| r.0);
    let mut out = String::new();
    for (_, l) in rows { out.push_str(&l); out.push('\n'); }
    out
}

/// Wraps a link and records every packet that crosses it.
struct Traced<'a, L: Link> { inner: &'a mut L }
impl<'a, L: Link> Link for Traced<'a, L> {
    fn send(&mut self, pkt: &[u8]) -> Result<(), String> { trace_pkt(b'S', pkt); self.inner.send(pkt) }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        let r = self.inner.recv(timeout)?;
        if let Some(p) = &r { trace_pkt(b'R', p); }
        Ok(r)
    }
    fn real_time(&self) -> bool { self.inner.real_time() }
    fn usb_bcd(&self) -> Option<u16> { self.inner.usb_bcd() }
}

// Pauses the official Accessories app makes (measured in its captures); XPadZap used to send everything back to back.
const PAUSE_BEFORE_REQUEST: Duration = Duration::from_millis(1); // one USB poll where there was no measured pause
const PAUSE_AFTER_HASH: Duration = Duration::from_millis(76);   // after the controller's hash reply, before the data of a block
const PAUSE_AFTER_STATUS: Duration = Duration::from_millis(90); // after a block was accepted, before asking for the next one
const PAUSE_AFTER_WINDOW_ACK: Duration = Duration::from_millis(8);
const PAUSE_BEFORE_END_MARK: Duration = Duration::from_millis(12);

/// The official app sends its host clock message (`0d 20`) only while it writes the older 3.x images of the One S, and none
/// while it writes any 5.x image (One S 5.23 and Series X|S, all captured sessions). Do the same.
pub fn timestamps_wanted(stages: &[PlanStage]) -> bool { stages.first().map_or(true, |s| s.ver.0 < 5) }

/// What the host did, in order. Used by the replay tests and for the log in the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Info,
    Query(u32),
    Begin { stage: u32, addr: u32, len: u32, ver: (u16, u16, u32) },
    BlockBegin(u32),
    Data { addr: u32, sha256: String },
    /// A positive COMMIT reply. Attempted sends belong in the trace, not the completion count.
    Commit,
    Reset(u8),
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Op::Info => write!(f, "INFO"),
            Op::Query(s) => write!(f, "Q {s}"),
            Op::Begin { stage, addr, len, ver } => write!(f, "BEGIN {stage} {addr:x} {len} {}.{}.{}", ver.0, ver.1, ver.2),
            Op::BlockBegin(a) => write!(f, "BLK {a:x}"),
            Op::Data { addr, sha256 } => write!(f, "DATA {addr:x} {sha256}"),
            Op::Commit => write!(f, "COMMIT"),
            Op::Reset(a) => write!(f, "RESET {a}"),
        }
    }
}

pub struct PlanStage<'a> {
    pub stage: u32,
    pub addr: u32,
    pub len: u32,
    pub ver: (u16, u16, u32),
    pub data: &'a [u8],
}

/// The release classification and stage bytes cannot be replaced independently.
pub struct Plan<'a> {
    stages: Vec<PlanStage<'a>>,
    release: series::Release,
}
impl<'a> std::ops::Deref for Plan<'a> {
    type Target = [PlanStage<'a>];
    fn deref(&self) -> &Self::Target { &self.stages }
}

/// Stages the app flashes, in the order of the image's stage table. Parts the image flags as critical (the boot code at
/// 0x10000000) are never written. The Series layout check queries boot bounds separately.
pub fn plan(data: &[u8]) -> Result<Plan<'_>, String> {
    let img = image::parse(data)?;
    let problems = image::layout_problems(&img, "");
    if !problems.is_empty() { return Err(format!("this image has a layout XPadZap will not write: {}", problems.join("; "))); }
    let mut out = Vec::new();
    for s in &img.stages {
        if s.critical() { continue; }
        if !image::is_4k_aligned(s) { return Err(format!("stage {} is not 4 KB aligned: other flash layout, not supported", s.stage)); }
        out.push(PlanStage { stage: s.stage, addr: s.flash_addr, len: s.length, ver: (s.major, s.minor, s.build), data: image::stage_bytes(data, s) });
    }
    if out.is_empty() { return Err("image has no flashable stages".into()); }
    let release = series::classify(&img, data, &out)?;
    Ok(Plan { stages: out, release })
}

// ---- faults: what went wrong, what state the controller is in, what to do next (for the app, the log and bug reports) ----

/// How far an update got on the controller when it stopped. Decides the advice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// nothing has been written to the controller in this update
    Untouched,
    /// one or more earlier parts were written and verified; the current part was not started
    EarlierStagesDone,
    /// BEGIN was attempted, but no data was sent yet
    StageBegun,
    /// at least one data send was attempted
    StagePartial,
    /// COMMIT was attempted, but its outcome is unknown
    CommitUncertain,
    /// the part was committed, full verification is still outstanding
    StageCommitted,
}
impl State {
    pub fn code(&self) -> &'static str {
        match self { State::Untouched => "untouched", State::EarlierStagesDone => "earlier-parts-done", State::StageBegun => "part-begun", State::StagePartial => "part-partially-written", State::CommitUncertain => "commit-uncertain", State::StageCommitted => "part-committed" }
    }
    pub fn text(&self) -> &'static str {
        match self {
            State::Untouched => "no firmware was written in this run",
            State::EarlierStagesDone => "earlier parts were updated; the complete update is not verified",
            State::StageBegun => "a firmware write was requested; the controller may be in update mode",
            State::StagePartial => "firmware data may have been partially written",
            State::CommitUncertain => "a commit was requested but its outcome is unknown",
            State::StageCommitted => "a commit was acknowledged; the complete update is not verified",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    /// short stable name, quoted in reports: no-answer, data-stalled, link-error, bad-reply, identity-mismatch, begin-refused,
    /// component-in-use, hash-refused, block-rejected, commit-unexpected, not-kept, restart-loop, too-many-sessions, stopped
    pub code: &'static str,
    pub detail: String,
    pub stage: Option<u32>,
    pub block_addr: Option<u32>,
    /// the status byte the controller sent, where there was one
    pub status: Option<u8>,
    pub state: State,
}
impl Fault {
    fn lead(&self) -> &'static str {
        match self.code {
            "component-in-use" => "The controller says this part is in use. No safe alternative step is available.",
            "begin-refused" => "The controller refused to start this write. It may not accept this firmware, so XPadZap stopped instead of trying other ways.",
            "identity-mismatch" => "The controller identifies itself as a different model than the one XPadZap found. XPadZap stopped before the next write.",
            "bad-reply" | "hash-refused" | "commit-unexpected" => "The controller answered in a way XPadZap does not know, so it stopped rather than guess.",
            "block-rejected" => "The controller rejected a block of data.",
            "no-answer" | "data-stalled" => "The controller stopped answering.",
            "link-error" => "The USB connection failed.",
            "not-in-progress" => "The controller unexpectedly reported that no update is running.",
            "not-kept" => "A previously committed part no longer matches the expected version.",
            "restart-loop" | "too-many-sessions" => "The controller keeps restarting without getting further, so XPadZap stopped.",
            "stopped" => "The update was stopped on request, between steps.",
            _ => "The update stopped.",
        }
    }
    pub fn advice(&self) -> String {
        let cause = match self.code {
            "inconsistent-stages" | "verify-failed" | "preflight" => self.detail.as_str(),
            _ => self.lead(),
        };
        format!("Stop. Do not repeat this update. {} ({}). Save the log and seek independent help before any further write. For recovery, use Microsoft's Xbox Accessories app on Windows.", cause.trim_end_matches('.'), self.state.text())
    }
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({ "code": self.code, "detail": self.detail, "stage": self.stage, "block_addr": self.block_addr.map(|a| format!("0x{a:08x}")),
            "status": self.status, "controller_state": self.state.code(), "controller_state_text": self.state.text(), "advice": self.advice() })
    }
}
static FAULT: std::sync::Mutex<Option<Fault>> = std::sync::Mutex::new(None);
pub fn clear_fault() { *FAULT.lock().unwrap_or_else(|e| e.into_inner()) = None; }
/// The fault behind the last error returned by an update (None when it ended without one).
pub fn last_fault() -> Option<Fault> { FAULT.lock().unwrap_or_else(|e| e.into_inner()).clone() }
fn store_fault(f: Fault) {
    trace_note(&format!("FAULT {} state={} stage={:?} block={:?} status={:?}: {}", f.code, f.state.code(), f.stage, f.block_addr.map(|a| format!("{a:x}")), f.status, f.detail));
    *FAULT.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
}
fn classify(e: &str) -> &'static str {
    if e.contains("did not answer") { "no-answer" } else if e.contains("stopped acknowledging") { "data-stalled" } else { "link-error" }
}

pub enum Event { Info(String), Matched(u32), Block { stage: u32, done: u32, total: u32 } }

enum Incoming { Fw(Vec<u8>), Ack(gip::Ack), Announce, Malformed(&'static str), Other }

/// State carried across USB sessions, including a restart with no commit.
#[derive(Clone, Copy)]
struct WriteRisk {
    state: State,
    stage: Option<u32>,
    block_addr: Option<u32>,
    version_confirmed: bool,
}
impl WriteRisk {
    const NONE: Self = Self { state: State::Untouched, stage: None, block_addr: None, version_confirmed: false };

    fn fault(self, code: &'static str, detail: String) -> Fault {
        Fault { code, detail, stage: self.stage, block_addr: self.block_addr, status: None, state: self.state }
    }
}

pub struct Session<'l, L: Link> {
    link: &'l mut L,
    seq: u8,
    device_seq: Option<u8>,
    intervening_status: bool,
    pending_recheck: bool,
    gap_count: u8,
    request_ack: Option<(u8, u16)>,
    pub log: Vec<Op>,
    last_ts: Instant,
    t0: Instant,
    ts: bool,
    risk: WriteRisk,
    cur_stage: Option<u32>,
    cur_block: Option<u32>,
    strays: u8,
    fault_code: Option<&'static str>,
    expected_id: Option<(u16, u16)>,
    reset_disconnected: bool,
}

/// What came of one block.
enum Block { Skipped, Written }

const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const DATA_TIMEOUT: Duration = Duration::from_secs(30); // FIRST through END and its status, even with tiny windows
const DATA_STALLED: &str = "the controller stopped acknowledging data";
const COMMIT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SERIES_BLOCK_GAPS: u8 = 16;
const MAX_SESSION_STRAYS: u8 = 16;
const MAX_PAUSE_READS: usize = 32;

fn sha1_of(b: &[u8]) -> [u8; 20] { let mut h = Sha1::new(); h.update(b); h.finalize().into() }

impl<'l, L: Link> Session<'l, L> {
    pub fn new(link: &'l mut L) -> Self {
        Session { link, seq: 2, device_seq: None, intervening_status: false,
            pending_recheck: false, gap_count: 0, request_ack: None, log: Vec::new(), last_ts: Instant::now(), t0: Instant::now(), ts: true,
            risk: WriteRisk::NONE, cur_stage: None, cur_block: None, strays: 0, fault_code: None, expected_id: None, reset_disconnected: false }
    }

    fn record_risk(&mut self, state: State) {
        self.risk = WriteRisk { state, stage: self.cur_stage, block_addr: self.cur_block, version_confirmed: false };
    }

    fn fault(&mut self, code: &'static str, detail: String, status: Option<u8>) -> String {
        self.fault_code = Some(code);
        let mut fault = self.risk.fault(code, detail);
        if self.cur_stage.is_some() {
            if fault.state == State::StageCommitted && fault.stage != self.cur_stage {
                if self.risk.version_confirmed {
                    fault.state = State::EarlierStagesDone;
                } else if let Some(committed) = fault.stage {
                    fault.detail.push_str(&format!("; stage {committed} commit acknowledged but not yet verified"));
                }
            }
            fault.stage = self.cur_stage;
            fault.block_addr = self.cur_block;
        }
        fault.status = status;
        let detail = fault.detail.clone();
        store_fault(fault);
        detail
    }

    /// Records the fault and returns the error text.
    fn fail<T>(&mut self, code: &'static str, detail: String, status: Option<u8>) -> Result<T, String> {
        Err(self.fault(code, detail, status))
    }

    // Series GIP counts 1..=255, not 0..=255 (PR #1 trace 2: 254,255,1,2).
    fn successor(&self, n: u8) -> u8 {
        if n == 255 && self.expected_id == Some(series::SERIES) { 1 } else { n.wrapping_add(1) }
    }

    fn next_seq(&mut self) -> u8 { let s = self.seq; self.seq = self.successor(s); s }

    fn send_small(&mut self, cmd: u8, flags: u8, payload: &[u8]) -> Result<u8, String> {
        let seq = self.next_seq();
        let mut p = vec![cmd, flags, seq, payload.len() as u8];
        p.extend_from_slice(payload);
        self.link.send(&p)?;
        Ok(seq)
    }

    fn send_fw(&mut self, payload: &[u8]) -> Result<(), String> {
        let seq = self.send_small(0x0c, 0x30, payload)?;
        self.request_ack = Some((seq, payload.len() as u16));
        Ok(())
    }

    fn pump(&mut self, timeout: Duration, awaited: Option<u8>) -> Result<Option<Incoming>, String> {
        let p = match self.link.recv(timeout)? { Some(p) => p, None => return Ok(None) };
        if p.is_empty() { return Ok(Some(Incoming::Other)); }
        if p[0] == 0x02 {
            if self.expected_id == Some(series::SERIES) && !self.log.is_empty() && !matches!(self.log.last(), Some(Op::Reset(_))) {
                return Ok(Some(Incoming::Malformed("new announcement during a Series session")));
            }
            return Ok(Some(Incoming::Announce));
        }
        if p[0] == 0x01 {
            return Ok(Some(match gip::parse_ack(&p) {
                Some(a) => Incoming::Ack(a),
                None => Incoming::Malformed("malformed GIP acknowledgment"),
            }));
        }
        // The Series device's heartbeat shares its reply counter (observed
        // HASH 20, status 21, DATA 22). Only count an actually received,
        // contiguous status after firmware traffic has established the counter.
        // Do not let unsolicited reports walk it around to a stale reply.
        if self.expected_id == Some(series::SERIES) && self.device_seq.is_some()
            && !matches!(self.log.last(), Some(Op::Reset(_)))
            && p[0] == 3 {
            if !matches!(p.as_slice(), [3, 0x20, _, 4, _, _, _, _]) || self.intervening_status || self.device_seq.is_some_and(|n| self.successor(n) != p[2]) {
                return Ok(Some(Incoming::Malformed("unexpected GIP status sequence")));
            }
            self.intervening_status = true;
            self.device_seq = Some(p[2]);
            return Ok(Some(Incoming::Other));
        }
        if p[0] == 0x0c {
            if !(5..=64).contains(&p.len()) || p[1] != 0x30 || p.len() != 4 + p[3] as usize {
                return Ok(Some(Incoming::Malformed("malformed firmware reply frame")));
            }
            // An explicit refusal must survive even a late read or a failed
            // host ACK. Never ACK or reset a device reporting the wrong model.
            if p[4] == 0 && self.expected_id.is_some() {
                if let Err(("identity-mismatch", reason)) = validate_info(&p[4..], self.expected_id) {
                    return self.fail("identity-mismatch", reason, None);
                }
            }
            if self.expected_id == Some(series::SERIES) && p[2] == 0 {
                return Ok(Some(Incoming::Malformed("zero Series firmware sequence number")));
            }
            // A missing number is not evidence of a heartbeat. A single lost
            // number during a block can only trigger an independent readback,
            // never authorize a write, skip or commit on its own.
            if let Some(last) = self.device_seq.filter(|&last| p[2] != self.successor(last)) {
                let block_reply = matches!((awaited, &p[4..]), (Some(4), [4,0]))
                    || (awaited == Some(3) && p.len() == 26 && p[4..6] == [3,0]);
                if self.expected_id != Some(series::SERIES) || !block_reply
                    || self.request_ack.is_some() || self.cur_block.is_none() || self.pending_recheck
                    || self.intervening_status || self.gap_count >= MAX_SERIES_BLOCK_GAPS || p[2] != self.successor(self.successor(last)) {
                    return Ok(Some(Incoming::Malformed("duplicate or out-of-order firmware reply")));
                }
                self.pending_recheck = true;
                self.gap_count += 1;
            }
            self.device_seq = Some(p[2]);
            self.intervening_status = false;
            // Only wait_reply can acknowledge a frame, after checking its phase.
            return Ok(Some(Incoming::Fw(p)));
        }
        Ok(Some(Incoming::Other))
    }

    // A USB read (including a stalled endpoint retry) can return after its requested timeout.
    fn pump_until(&mut self, deadline: Instant, poll: Duration, awaited: Option<u8>) -> Result<Option<Incoming>, String> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { return Ok(None); }
        let packet = self.pump(left.min(poll), awaited)?;
        if Instant::now() >= deadline { return Ok(None); }
        match packet {
            Some(Incoming::Malformed(detail)) => self.fail("bad-reply", detail.into(), None),
            _ => Ok(packet),
        }
    }

    // Only One S tolerates an unrelated reply or old data ACK per wait, with a
    // session cap so strays cannot walk the device counter through a full turn.
    // An 8-bit number reused after legitimate traffic is not proof of freshness.
    fn note_stray(&mut self, seen: &mut bool) -> Result<(), String> {
        if self.expected_id == Some(series::SERIES) || *seen || self.strays >= MAX_SESSION_STRAYS {
            return self.fail("bad-reply", "too many stray firmware replies or ACKs".into(), None);
        }
        *seen = true;
        self.strays += 1;
        Ok(())
    }

    fn wait_reply(&mut self, cmd: u8, timeout: Duration) -> Result<Vec<u8>, String> {
        self.wait_reply_until(cmd, Instant::now() + timeout)
    }

    fn wait_reply_until(&mut self, cmd: u8, deadline: Instant) -> Result<Vec<u8>, String> {
        let mut stray = false;
        while let Some(packet) = self.pump_until(deadline, Duration::MAX, Some(cmd))? {
            match packet {
                Incoming::Ack(a) if a.cmd == 0x0c => {
                    if self.request_ack != Some((a.seq, a.received)) || a.window != 0 {
                        return self.fail("bad-reply", "unexpected firmware request ACK".into(), None);
                    }
                    self.request_ack = None;
                }
                Incoming::Fw(_) if self.request_ack.is_some() => {
                    return self.fail("bad-reply", "firmware reply before the current request ACK".into(), None);
                }
                Incoming::Fw(p) => {
                    let m = &p[4..];
                    if m[0] != cmd {
                        if m[0] <= 0x05 {
                            return self.fail("bad-reply", format!("out-of-phase firmware reply {:02x} while waiting for {cmd:02x}", m[0]), None);
                        }
                        self.note_stray(&mut stray)?;
                        trace_note(&format!("ignored a message that does not answer command {cmd:02x}: {}", image::hex(m)));
                    }
                    self.link.send(&[0x01, 0x20, p[2], 0x09, 0x00, 0x0c, 0x20, p[3], 0x00, 0, 0, 0, 0])?;
                    if Instant::now() >= deadline { break; }
                    if m[0] == cmd { return Ok(m.to_vec()); }
                }
                _ => {}
            }
        }
        Err(if stray { "the controller did not answer in time (only an unrelated reply arrived)".into() }
            else { "the controller did not answer in time".into() })
    }

    // Unlike a reply timeout, silence here allows another send. Even a read
    // returning after its timeout must not hide traffic preceding that send.
    fn observe_no_firmware(&mut self, timeout: Duration, unexpected: &str) -> Result<Option<Incoming>, String> {
        let detail = match self.pump(timeout, None)? {
            Some(Incoming::Malformed(detail)) => detail,
            Some(Incoming::Fw(_)) | Some(Incoming::Ack(gip::Ack { cmd: 0x0c, .. })) => unexpected,
            packet => return Ok(packet),
        };
        // A cancellation handback can already have a recorded primary fault.
        if self.fault_code.is_some() { return Err(detail.into()); }
        self.fail("bad-reply", detail.into(), None)
    }

    fn wait_announce(&mut self) -> Result<(), String> {
        self.wait_announce_until(Instant::now() + Duration::from_secs(3))
    }

    fn wait_announce_until(&mut self, deadline: Instant) -> Result<(), String> {
        // The announcement may already have passed, but a broken link is not a missed announcement.
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { return Ok(()); }
            let packet = self.observe_no_firmware(left.min(Duration::from_millis(200)), "unsolicited firmware traffic before power-on")?;
            if matches!(packet, Some(Incoming::Announce)) { return Ok(()); }
        }
    }

    fn power_on(&mut self) -> Result<(), String> { self.send_small(0x05, 0x20, &[0x00]).map(|_| ()) }
    /// LED on, as the Accessories app does right after power-on (`0a 20 <seq> 03 00 01 14` in every captured session).
    fn led(&mut self) -> Result<(), String> { self.send_small(0x0a, 0x20, &[0x00, 0x01, 0x14]).map(|_| ()) }
    fn reset(&mut self) -> Result<(), String> { self.log.push(Op::Reset(7)); self.send_small(0x05, 0x20, &[0x07]).map(|_| ()) }

    /// The captures show the controller keeps running for a second or so after the reset command, and the app keeps
    /// sending its timestamps meanwhile. Do the same, so the system driver does not grab it in that moment.
    fn reset_and_linger(&mut self) -> Result<(), String> {
        self.reset().map_err(|e| format!("controller reset failed: {e}"))?;
        if self.link.real_time() {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(2) {
                let read = self.observe_no_firmware(Duration::from_millis(100), "unexpected firmware traffic after reset");
                if let Err(e) = read {
                    if e == DISCONNECTED { self.reset_disconnected = true; break; }
                    return Err(e);
                }
                if self.last_ts.elapsed() >= Duration::from_millis(500) {
                    if let Err(e) = self.timestamp() {
                        if e == DISCONNECTED { self.reset_disconnected = true; break; }
                        return Err(e);
                    }
                }
            }
        }
        Ok(())
    }

    fn info(&mut self, id: Option<(u16, u16)>) -> Result<(), String> {
        let r = self.info_raw()?;
        check_info(&r, id)
    }

    /// The controller's reply to the info request, exactly as it came (not checked).
    fn info_raw(&mut self) -> Result<Vec<u8>, String> {
        self.log.push(Op::Info);
        self.send_fw(&[0x00])?;
        self.wait_reply(0x00, REPLY_TIMEOUT)
    }

    fn query(&mut self, stage: u32) -> Result<(u16, u16, u32), String> {
        let r = self.query_raw(stage)?;
        parse_query_reply(&r, stage).ok_or_else(|| format!("unexpected reply when asking for stage {stage}"))
    }

    /// The controller's reply to a version question for one stage, exactly as it came (not checked).
    fn query_raw(&mut self, stage: u32) -> Result<Vec<u8>, String> {
        self.log.push(Op::Query(stage));
        let mut p = vec![0x01];
        p.extend_from_slice(&stage.to_le_bytes());
        self.send_fw(&p)?;
        self.wait_reply(0x01, REPLY_TIMEOUT)
    }

    fn begin(&mut self, s: &PlanStage) -> Result<u8, String> {
        self.log.push(Op::Begin { stage: s.stage, addr: s.addr, len: s.len, ver: s.ver });
        let mut p = vec![0x02];
        for v in [s.stage, s.addr, s.len] { p.extend_from_slice(&v.to_le_bytes()); }
        p.extend_from_slice(&s.ver.0.to_le_bytes());
        p.extend_from_slice(&s.ver.1.to_le_bytes());
        p.extend_from_slice(&s.ver.2.to_le_bytes());
        let prior = self.risk;
        if matches!(prior.state, State::Untouched | State::StageCommitted | State::EarlierStagesDone) {
            self.record_risk(State::StageBegun);
        }
        self.send_fw(&p)?;
        let r = self.wait_reply(0x02, REPLY_TIMEOUT)?;
        if r.len() != 2 { return self.fail("bad-reply", format!("unexpected reply to begin ({})", image::hex(&r)), None); }
        if r[1] != 0 { self.risk = prior; }
        Ok(r[1])
    }

    fn timestamp(&mut self) -> Result<(), String> {
        if !self.ts { return Ok(()); }
        let us = (self.t0.elapsed().as_micros() as u32).wrapping_add(1_000_000);
        let mut p = vec![0x00];
        p.extend_from_slice(&us.to_le_bytes());
        self.last_ts = Instant::now();
        self.send_small(0x0d, 0x20, &p).map(|_| ())
    }

    fn wait_data_ack(&mut self, seq: u8, deadline: Instant) -> Result<gip::Ack, String> {
        let mut stray = false;
        while Instant::now() < deadline {
            if self.ts && self.last_ts.elapsed() >= Duration::from_millis(500) { self.timestamp()?; }
            match self.pump_until(deadline, Duration::from_millis(250), None)? {
                Some(Incoming::Ack(a)) if a.seq == seq => return Ok(a),
                Some(Incoming::Ack(a)) if a.cmd == 0x0c => self.note_stray(&mut stray)?,
                Some(Incoming::Fw(_)) => return self.fail("bad-reply", "firmware reply before the end of the data transfer".into(), None),
                _ => {} // unrelated traffic never extends the deadline
            }
        }
        Err(DATA_STALLED.into())
    }

    // Reuse the pacing delay to require a quiet read before the next send.
    // This cannot exclude arrivals after the read or during a send.
    fn wait_quiet(&mut self, pause: Duration, deadline: Option<Instant>, unexpected: &str) -> Result<(), String> {
        let until = Instant::now() + pause;
        if deadline.is_some_and(|d| until >= d) { return Err(DATA_STALLED.into()); }
        let mut timeout = pause;
        for _ in 0..MAX_PAUSE_READS {
            let had_status = self.intervening_status;
            let packet = self.observe_no_firmware(timeout, unexpected)?;
            if deadline.is_some_and(|d| Instant::now() >= d) { return Err(DATA_STALLED.into()); }
            if packet.is_none() { return Ok(()); }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                // A Series heartbeat on the last poll is not itself a quiet read.
                // Require one more bounded poll, without extending the data deadline.
                if had_status || !self.intervening_status { break; }
                timeout = Duration::from_millis(1);
                if deadline.is_some_and(|d| Instant::now() + timeout >= d) { return Err(DATA_STALLED.into()); }
                continue;
            }
            // Round up to whole USB milliseconds: don't shorten the pause or
            // turn a sub-millisecond remainder into an infinite (zero) wait.
            timeout = Duration::from_millis(left.as_nanos().div_ceil(1_000_000) as u64);
        }
        self.fail("bad-reply", "no quiet read before the next firmware send".into(), None)
    }

    fn wait_data_pause(&mut self, pause: Duration, deadline: Instant) -> Result<(), String> {
        self.wait_quiet(pause, Some(deadline), "unexpected firmware traffic before the end of the data transfer")
    }

    fn send_data(&mut self, payload: &[u8]) -> Result<Vec<u8>, String> {
        self.send_data_until(payload, Instant::now() + DATA_TIMEOUT)
    }

    /// A window is outstanding until the device confirms exactly its end. Never seek from a device-supplied offset.
    fn send_data_until(&mut self, payload: &[u8], deadline: Instant) -> Result<Vec<u8>, String> {
        if Instant::now() >= deadline { return Err(DATA_STALLED.into()); }
        let seq = self.next_seq();
        let mut ack_deadline = deadline.min(Instant::now() + REPLY_TIMEOUT);
        self.link.send(&gip::first_chunk(0x0c, seq, payload))?;
        let mut sent = payload.len().min(gip::CHUNK_DATA);
        loop {
            let ack = self.wait_data_ack(seq, ack_deadline)?;
            let window = ack.window as usize;
            let remaining = payload.len() - sent;
            if ack.cmd != 0x0c || ack.received as usize != sent || window > remaining.min(gip::MAX_WINDOW)
                || (remaining != 0 && window == 0) {
                return self.fail("bad-reply", format!("invalid data ACK: command {:02x}, received {}, window {window}, sent {sent} of {}", ack.cmd, ack.received, payload.len()), None);
            }
            if remaining == 0 {
                self.wait_data_pause(PAUSE_BEFORE_END_MARK, deadline)?;
                if Instant::now() >= deadline { return Err(DATA_STALLED.into()); }
                let end = gip::varint2_pub(payload.len());
                self.link.send(&[0x0c, gip::FLAG_MID, seq, 0x00, end[0], end[1]])?;
                if Instant::now() >= deadline { return Err(DATA_STALLED.into()); }
                return self.wait_reply_until(0x04, deadline.min(Instant::now() + REPLY_TIMEOUT));
            }
            ack_deadline = deadline.min(Instant::now() + REPLY_TIMEOUT);
            self.wait_data_pause(PAUSE_AFTER_WINDOW_ACK, ack_deadline)?;
            for p in gip::window_chunks(0x0c, seq, payload, sent, window) {
                // A queued window ACK cannot cover a LAST we haven't sent.
                if p[1] == gip::FLAG_LAST && window > gip::CHUNK_DATA {
                    self.wait_data_pause(PAUSE_BEFORE_REQUEST, ack_deadline)?;
                }
                if Instant::now() >= ack_deadline { return Err(DATA_STALLED.into()); }
                self.link.send(&p)?;
            }
            sent += window;
        }
    }

    fn read_hash(&mut self, addr: u32) -> Result<[u8; 20], String> {
        self.cur_block = Some(addr);
        self.log.push(Op::BlockBegin(addr));
        let mut request = [0; 9];
        request[0] = 3;
        request[1..5].copy_from_slice(&addr.to_le_bytes());
        request[5..].copy_from_slice(&4096u32.to_le_bytes());
        self.send_fw(&request)?;
        let r = self.wait_reply(0x03, REPLY_TIMEOUT)?;
        match r.as_slice() {
            [3, 0, hash @ ..] if hash.len() == 20 => Ok(hash.try_into().unwrap()),
            [3, 9, ..] => not_in_progress(self),
            [3, status, ..] if *status != 0 => self.fail("hash-refused", format!("the controller refused the hash request for block 0x{addr:08x} (status {status})"), Some(*status)),
            _ => self.fail("bad-reply", format!("unexpected reply for block 0x{addr:08x} ({})", image::hex(&r)), None),
        }
    }

    // No DATA retransmission. Use a new request, ACK and contiguous, matching
    // device hash for this exact address. A gap on the recheck is terminal.
    fn confirm_block(&mut self, addr: u32, expected: [u8; 20]) -> Result<(), String> {
        self.wait_quiet(PAUSE_AFTER_STATUS, None, "unexpected traffic before hash confirmation")?;
        if self.read_hash(addr)? != expected {
            return self.fail("bad-reply", "independent block hash after sequence gap did not confirm the data".into(), None);
        }
        self.pending_recheck = false;
        trace_note("confirmed block hash after a single missing sequence number");
        Ok(())
    }

    fn block_hash(&mut self, addr: u32) -> Result<[u8; 20], String> {
        let hash = self.read_hash(addr)?;
        if self.pending_recheck { self.confirm_block(addr, hash)?; }
        Ok(hash)
    }

    // Verify the entire stage before COMMIT, including skipped blocks and
    // padding. A mismatch here must never fall through to the DATA path.
    fn verify_stage(&mut self, stage: &PlanStage) -> Result<(), String> {
        for (i, bytes) in stage.data.chunks_exact(4096).enumerate() {
            let addr = stage.addr + i as u32 * 4096;
            if self.block_hash(addr)? != sha1_of(bytes) {
                return self.fail("verify-failed", format!("stage {} block {} did not match before commit", stage.stage, i + 1), None);
            }
            self.wait_quiet(PAUSE_BEFORE_REQUEST, None, "unexpected firmware traffic after verification hash")?;
        }
        Ok(())
    }

    fn block(&mut self, s: &PlanStage, index: usize) -> Result<Block, String> {
        let off = index * 0x1000;
        let addr = s.addr + off as u32;
        let new = &s.data[off..off + 0x1000];
        let target = sha1_of(new);
        if self.block_hash(addr)? == target { return Ok(Block::Skipped); }
        let mut msg = Vec::with_capacity(8 + 0x1000);
        msg.extend_from_slice(&4u32.to_le_bytes()); // constant 4 in every captured block, whatever the stage (it is not the stage number)
        msg.extend_from_slice(&addr.to_le_bytes());
        msg.extend_from_slice(new);
        let mut h = Sha256::new(); h.update(&msg);
        self.wait_quiet(PAUSE_AFTER_HASH, None, "unexpected firmware traffic before FIRST")?;
        self.log.push(Op::Data { addr, sha256: image::hex(&h.finalize()) });
        if self.risk.state != State::CommitUncertain { self.record_risk(State::StagePartial); }
        let st = self.send_data(&msg)?;
        if st.as_slice() == [0x04, 0x09] { return not_in_progress(self); }
        if st.as_slice() != [0x04, 0x00] {
            let status = st.get(1).copied();
            return self.fail("block-rejected", format!("the controller rejected block 0x{addr:08x} (reply {})", image::hex(&st)), status);
        }
        if self.pending_recheck { self.confirm_block(addr, target)?; }
        Ok(Block::Written)
    }

    /// Ok(true) = committed (the controller asks for its restart), Ok(false) = the controller says no update is running.
    fn commit(&mut self) -> Result<bool, String> {
        self.cur_block = None;
        self.record_risk(State::CommitUncertain);
        self.send_fw(&[0x05])?;
        let r = self.wait_reply(0x05, COMMIT_TIMEOUT)?;
        match r.as_slice() {
            [0x05, 0x03] => {
                self.log.push(Op::Commit);
                self.record_risk(State::StageCommitted);
                Ok(true)
            }
            [0x05, 0x09] => Ok(false),
            _ => { let status = r.get(1).copied(); self.fail("commit-unexpected", format!("unexpected reply to commit ({})", image::hex(&r)), status) }
        }
    }
}

/// A well-formed stage-version reply: `01 00 <stage u32> <major u16> <minor u16> <build u32> ...`.
pub fn parse_query_reply(r: &[u8], stage: u32) -> Option<(u16, u16, u32)> {
    if r.len() < 14 || r[0] != 0x01 || r[1] != 0x00 || u32::from_le_bytes([r[2], r[3], r[4], r[5]]) != stage { return None; }
    Some((u16::from_le_bytes([r[6], r[7]]), u16::from_le_bytes([r[8], r[9]]), u32::from_le_bytes([r[10], r[11], r[12], r[13]])))
}

pub struct ProbeStage { pub stage: u32, pub raw: Vec<u8>, pub ver: Option<(u16, u16, u32)>, pub expected: (u16, u16, u32) }

/// What a read-only probe learned. `error` also covers malformed replies and interrupted reads.
pub struct ProbeResult { pub info: Option<Vec<u8>>, pub stages: Vec<ProbeStage>, pub error: Option<String> }

/// Read-only: the same opening as an update (power-on, info request, one version question per stage), then stop.
/// It never sends begin, firmware data or commit.
pub fn probe_session<L: Link>(link: &mut L, stages: &[PlanStage], on: &mut dyn FnMut(Event)) -> Result<ProbeResult, String> {
    probe_session_reset(link, stages, false, on)
}

/// Same as `probe_session`. With `reset` the controller is restarted at the end, exactly the way an update ends each stage
/// (power reset, then a short linger): it drops off the bus and comes back as after a plug-in, so the system driver gets a
/// clean controller instead of one left in the middle of a conversation it knows nothing about.
pub fn probe_session_reset<L: Link>(link: &mut L, stages: &[PlanStage], reset: bool, on: &mut dyn FnMut(Event)) -> Result<ProbeResult, String> {
    let (probe, cleanup) = probe_session_checked(link, stages, reset, None, on)?;
    if let Err(e) = cleanup {
        return Err(match probe.error { Some(prior) => format!("{prior}; {e}"), None => e });
    }
    Ok(probe)
}

/// Keep the replies separate from the reset outcome: a failed reset must
/// neither erase a wrong build during verification nor count as restoration.
/// An explicit identity mismatch ends the session without a reset or a wait
/// for a new enumeration of what may be an entirely different controller.
/// Successful cleanup reports whether this handle observed USB device loss.
pub(crate) fn probe_session_checked<L: Link>(link: &mut L, stages: &[PlanStage], reset: bool, id: Option<(u16, u16)>, on: &mut dyn FnMut(Event)) -> Result<(ProbeResult, Result<bool, String>), String> {
    probe_with_layout(link, stages, reset, id, on, None)
}

pub(crate) fn probe_with_layout<L: Link>(link: &mut L, stages: &[PlanStage], reset: bool, id: Option<(u16, u16)>, on: &mut dyn FnMut(Event), main_finished: Option<bool>) -> Result<(ProbeResult, Result<bool, String>), String> {
    let mut s = Session::new(link);
    s.expected_id = id;
    s.ts = timestamps_wanted(stages);
    let check_stop = || -> Result<(), String> {
        if id.is_some() && stop_requested() { return Err("read-only check stopped on request".into()); }
        Ok(())
    };
    let setup = (|| -> Result<(), String> {
        check_stop()?;
        s.wait_announce()?;
        check_stop()?;
        s.power_on()?;
        check_stop()?;
        s.led()?;
        check_stop()?;
        s.timestamp()?;
        if s.link.real_time() { std::thread::sleep(Duration::from_millis(120)); }
        Ok(())
    })();
    let mut res = ProbeResult { info: None, stages: Vec::new(), error: None };
    if !reset && setup.is_err() { return Ok((res, setup.map(|_| false))); }
    let query = (|| -> Result<(), String> {
        setup?;
        check_stop()?;
        let info = s.info_raw()?;
        let identity = check_info(&info, id);
        res.info = Some(info);
        identity?;
        let series_plan = id == Some(series::SERIES) && stages.iter().any(|st| !st.data.is_empty());
        if main_finished.is_some() || series_plan {
            series::check_protocol(res.info.as_deref().unwrap())?;
        }
        if main_finished.is_some() { series::check_other_partitions(&mut s, false)?; }
        for st in stages {
            check_stop()?;
            let raw = s.query_raw(st.stage)?;
            // Preserve the observed build even when its partition map is wrong.
            let layout = if let Some(done) = main_finished {
                series::check_partition(st.stage, &raw, done)
            } else if series_plan && s.link.usb_bcd() == Some(0x0509) {
                series::check_old_reply(st.stage, &raw)
            } else { Ok(()) };
            let ver = parse_query_reply(&raw, st.stage);
            res.stages.push(ProbeStage { stage: st.stage, raw, ver, expected: st.ver });
            layout?;
            if ver.is_none() { return Err(format!("malformed version reply for stage {}", st.stage)); }
            on(Event::Info(format!("stage {} answered", st.stage)));
        }
        Ok(())
    })();
    if let Err(reason) = query {
        if s.fault_code == Some("identity-mismatch") { return Err(format!("{reason}; no reset sent, input restoration unconfirmed")); }
        res.error = Some(reason);
    }
    let cleanup = if reset { s.reset_and_linger() } else { Ok(()) };
    Ok((res, cleanup.map(|_| s.reset_disconnected)))
}

/// Only restarts the controller (power-on as in every session, then the same power reset and linger an update ends with).
/// For the case where XPadZap has read the controller, found nothing to do, and must leave it as a plug-in does.
pub fn hand_back<L: Link>(link: &mut L, stages: &[PlanStage]) -> Result<(), String> {
    let mut s = Session::new(link);
    s.ts = timestamps_wanted(stages);
    s.power_on()?;
    s.reset_and_linger()
}

pub enum End { Done, Reboot { stage_index: usize, flashed: bool } }

/// Is this reply to the info request what a real controller of the expected model sends? Layout seen on every pad so far:
/// `00 00 02 00 <vid lo> <vid hi> <pid lo> <pid hi> ...`. With `id` given, the controller must name the same USB ids as the one we found.
pub fn check_info(r: &[u8], id: Option<(u16, u16)>) -> Result<(), String> {
    validate_info(r, id).map_err(|(_, reason)| reason)
}

fn validate_info(r: &[u8], id: Option<(u16, u16)>) -> Result<(), (&'static str, String)> {
    if !r.starts_with(&[0, 0]) { return Err(("bad-reply", "unexpected reply to the info request".into())); }
    if let Some((vid, pid)) = id {
        if r.len() < 8 { return Err(("bad-reply", "the controller's identity reply is too short".into())); }
        let (v, p) = (u16::from_le_bytes([r[4], r[5]]), u16::from_le_bytes([r[6], r[7]]));
        if (v, p) != (vid, pid) { return Err(("identity-mismatch", format!("the controller says it is {v:04x}:{p:04x} but it was found as {vid:04x}:{pid:04x}"))); }
    }
    Ok(())
}

type Version = (u16, u16, u32);
const ONE_S: (u16, u16) = (0x045e, 0x02ea);
const INCOMPLETE: Version = (0, 0, 0);

pub(crate) fn check_descriptor(bcd: u16, (major, minor, _): Version) -> Result<(), String> {
    if (bcd >> 8, bcd & 0xff) != (major, minor) {
        return Err(format!("USB firmware {}.{} contradicts stage 2 ({major}.{minor})", bcd >> 8, bcd & 0xff));
    }
    Ok(())
}

// One S has no captured BCD rule for a mixed tuple after a commit. Bound
// transitions to the previous descriptor or target; never infer progress
// from a descriptor change, nor allow a change on a restart-only BEGIN.
fn one_s_descriptor(bcd: u16, previous: Option<u16>, committed: bool, stages: &[PlanStage], versions: &[Version]) -> Result<(), String> {
    let main = stages.iter().position(|st| st.stage == 2).ok_or("missing One S main component")?;
    if let Some(prev) = previous {
        if bcd != prev && (!committed || check_descriptor(bcd, stages[main].ver).is_err()) {
            return Err("One S USB firmware changed outside an acknowledged transition".into());
        }
    }
    if previous.is_none() || stages.iter().map(|s| s.ver).eq(versions.iter().copied()) {
        check_descriptor(bcd, versions[main])?;
    }
    Ok(())
}

const ONE_S_OLD: Version = (3, 1, 1221);
const ONE_S_OLD_4: Version = (3, 1, 152);
const ONE_S_NEW: Version = (5, 23, 6);
const ONE_S_NEW_4: Version = (5, 23, 330);

// Reject impossible starts before the reset. A match cannot replace the component scan.
pub(crate) fn check_one_s_start(id: (u16, u16), bcd: u16, confirmed: Option<Version>) -> Result<(), &'static str> {
    if id == ONE_S && ![ONE_S_OLD, ONE_S_NEW].into_iter().any(|main| {
        confirmed.map_or(true, |v| v == main) && check_descriptor(bcd, main).is_ok()
    }) {
        return Err("One S USB firmware and any confirmed source must agree with 3.1.1221 or 5.23.6");
    }
    Ok(())
}

// Validate the target before a resetting preflight, independently of the source.
pub(crate) fn known_one_s_target(stages: &[PlanStage]) -> Option<Version> {
    if stages.iter().any(|s| s.data.len() != s.len as usize) { return None; }
    let layout = stages.iter().map(|s| (s.stage, s.addr, s.len, s.ver));
    if layout.clone().eq([
        (4, 0x1002_7000, 0x7e000, ONE_S_NEW_4), (3, 0x1002_7000, 0x7e000, ONE_S_NEW), (2, 0x1000_5000, 0x22000, ONE_S_NEW),
    ]) { Some(ONE_S_NEW) } else if layout.eq([
        (2, 0x1000_5000, 0x1e000, ONE_S_OLD), (4, 0x1002_3000, 0x82000, ONE_S_OLD_4), (3, 0x1002_3000, 0x82000, ONE_S_OLD),
    ]) { Some(ONE_S_OLD) } else { None }
}

// Only these complete One S tuples and layouts have a recorded transition
// through stage 3 = 0 after 4. The extra checked scans were not captured.
fn known_one_s_pair(stages: &[PlanStage], source: &[Version]) -> bool {
    match known_one_s_target(stages) {
        Some(ONE_S_NEW) => source == [ONE_S_OLD_4, ONE_S_OLD, ONE_S_OLD] || source == [ONE_S_NEW_4, ONE_S_NEW, ONE_S_NEW],
        Some(ONE_S_OLD) => source == [ONE_S_NEW, ONE_S_NEW_4, ONE_S_NEW] || source == [ONE_S_OLD, ONE_S_OLD_4, ONE_S_OLD],
        _ => false,
    }
}

/// Also used by the API before journaling. A shared pair must be identifiable
/// before any other component can be written, even if 2 precedes 4 in the plan.
fn check_source(id: (u16, u16), stages: &[PlanStage], versions: &[Version]) -> Result<Option<usize>, &'static str> {
    if stages.is_empty() || stages.len() != versions.len() || versions.contains(&INCOMPLETE) {
        return Err("a complete, nonzero preflight snapshot is required");
    }
    if stages.iter().enumerate().any(|(i, s)| stages[..i].iter().any(|prev| prev.stage == s.stage)) {
        return Err("duplicate component in the update plan");
    }
    if id == ONE_S && !known_one_s_pair(stages, versions) {
        return Err("One S requires a complete known 3.1.1221 or 5.23.6 source and target");
    }
    let (Some(four), Some(three)) = (stages.iter().position(|s| s.stage == 4), stages.iter().position(|s| s.stage == 3)) else {
        return Ok(None);
    };
    let (a, b) = (&stages[four], &stages[three]);
    if a.addr >= b.addr.saturating_add(b.len) || b.addr >= a.addr.saturating_add(a.len) { return Ok(None); }
    if three != four + 1 || a.addr != b.addr || a.len != b.len {
        return Err("unsupported shared stage 4/3 layout");
    }
    if versions[four] != a.ver && versions[three] == b.ver {
        return Err("cannot start shared stage 4 when stage 3 is already current");
    }
    Ok(Some(three))
}

enum Snapshot {
    Checked(Vec<Version>),
    #[cfg(test)]
    OneSReplay { resume: Option<usize> },
}

struct Update {
    id: (u16, u16),
    snapshot: Snapshot,
    flashed: Vec<bool>,
    shared_three: Option<usize>,
    allow_zero_three: bool,
    series_four_restart: bool,
    just_committed: Option<usize>,
    last_bcd: Option<u16>,
}

impl Update {
    fn checked(id: (u16, u16), stages: &[PlanStage], versions: &[Version]) -> Result<Self, String> {
        let shared_three = check_source(id, stages, versions).map_err(refuse_approval)?;
        let allow_zero_three = id == series::SERIES || id == ONE_S;
        Ok(Self { id, snapshot: Snapshot::Checked(versions.to_vec()), flashed: vec![false; stages.len()],
            shared_three, allow_zero_three, series_four_restart: false, just_committed: None, last_bcd: None })
    }

    fn reboot(&mut self, index: usize, target: Version, flashed: bool) {
        match &mut self.snapshot {
            Snapshot::Checked(expected) => if flashed { expected[index] = target; },
            #[cfg(test)]
            Snapshot::OneSReplay { resume } => *resume = Some(index),
        }
        if flashed {
            self.flashed[index] = true;
            self.just_committed = Some(index);
        }
    }

    fn pending_three(&self) -> Option<usize> {
        self.shared_three.filter(|&i| self.flashed[i - 1] && !self.flashed[i])
    }

    // A graceful stop must not split a shared pair or skip checking 3's return.
    // This is a protocol boundary, not evidence of physical recoverability.
    fn defer_stop(&self) -> bool {
        // Even restart-only BEGIN(4) can disrupt stage 3. Finish the return
        // scan first. An unchanged pad can stop there; a confirmed zero must
        // stay protected through the same-run pair, including another restart.
        self.series_four_restart
            || (self.id == series::SERIES && matches!(&self.snapshot, Snapshot::Checked(v) if v == &series::RESTARTED_FOUR))
            || self.pending_three().is_some()
            || self.shared_three.is_some_and(|i| self.just_committed == Some(i))
    }

    fn check_stop<L: Link>(&self, s: &mut Session<L>) -> Result<(), String> {
        if stop_requested() && !self.defer_stop() {
            return s.fail("stopped", "stopped before the next step, as requested".into(), None);
        }
        Ok(())
    }
}

/// One USB session (from enumeration to the next reset). Only acknowledged
/// commits advance a stage to target. No committed stage is written twice.
fn run_session<L: Link>(s: &mut Session<L>, stages: &[PlanStage], update: &mut Update, on: &mut dyn FnMut(Event)) -> Result<End, String> {
    s.ts = timestamps_wanted(stages);
    s.expected_id = Some(update.id);
    update.check_stop(s)?;
    s.wait_announce()?;
    update.check_stop(s)?;
    s.power_on()?;
    update.check_stop(s)?;
    s.led()?;
    update.check_stop(s)?;
    s.timestamp()?;
    if s.link.real_time() { std::thread::sleep(Duration::from_millis(120)); } // the app waits about this long before its first query
    let series = update.id == series::SERIES;
    let resume: Option<usize> = match update.snapshot {
        Snapshot::Checked(_) => None,
        #[cfg(test)]
        Snapshot::OneSReplay { resume } => resume,
    };
    if resume.is_none() {
        update.check_stop(s)?;
        let r = s.info_raw()?;
        if let Err((code, e)) = validate_info(&r, Some(update.id)) {
            return s.fail(code, format!("{e} (reply {})", image::hex(&r)), None);
        }
        if series {
            if let Err(e) = series::check_protocol(&r) { return s.fail("inconsistent-stages", e, None); }
        }
    }
    let layout = if series { series::main_layout(update) } else { None };
    if layout.is_some() {
        series::check_other_partitions(s, update.defer_stop())?;
    }
    let start = resume.unwrap_or(0);
    let after_four_restart = update.series_four_restart;
    let mut versions = Vec::with_capacity(stages.len());
    let mut mismatch = None;
    for i in start..stages.len() {
        update.check_stop(s)?;
        let st = &stages[i];
        let v = query_checked(s, st.stage, layout)?;
        versions.push(v);
        if s.risk.state == State::StageCommitted && s.risk.stage == Some(st.stage) && v == st.ver {
            s.risk.version_confirmed = true;
        }
        if v != st.ver && update.flashed[i] {
            return s.fail("not-kept", format!("stage {} still differs after it was written, stopping without writing it again", st.stage), None);
        }
        // A concurrent stop must not hide an inconsistency already observed.
        // Freeze the first authorized zero observation. A restart alone is not
        // a commit; the Series exception is only for the immediately following scan.
        match &mut update.snapshot {
            Snapshot::Checked(expected) => {
                if after_four_restart && st.stage == 3 && versions == series::RESTARTED_FOUR {
                    expected[i] = INCOMPLETE;
                    trace_note("stage 3 reports zero after BEGIN(4) restart; stage 4 still pending");
                } else if update.shared_three == Some(i) && update.allow_zero_three && update.just_committed == Some(i - 1) && v == INCOMPLETE {
                    expected[i] = INCOMPLETE;
                }
                if v != expected[i] {
                    return s.fail("inconsistent-stages", format!("stage {} changed since preflight outside the approved transition", st.stage), None);
                }
            }
            #[cfg(test)]
            Snapshot::OneSReplay { .. } => {}
        }
        if v != st.ver {
            mismatch.get_or_insert(i);
            if resume.is_some() { break; }
        }
    }
    match &update.snapshot {
        Snapshot::Checked(_) => {
            if series || update.id == ONE_S {
                let bcd = s.link.usb_bcd();
                let next = match bcd {
                    None => Err("missing USB firmware descriptor".into()),
                    Some(v) if series => series::next_stage(v, &versions, update),
                    Some(v) => one_s_descriptor(v, update.last_bcd, update.just_committed.is_some(), stages, &versions)
                        .map(|_| update.pending_three().or(mismatch)),
                };
                mismatch = next.map_err(|e| {
                    s.cur_stage = Some(2);
                    s.fault("inconsistent-stages", e, None)
                })?;
                update.last_bcd = bcd;
            }
        }
        #[cfg(test)]
        Snapshot::OneSReplay { .. } => {}
    }
    update.series_four_restart = false;
    update.just_committed = None;
    for (st, &version) in stages[start..].iter().zip(&versions) {
        if version == st.ver { on(Event::Matched(st.stage)); }
    }
    if stop_requested() && !update.defer_stop() {
        s.cur_stage = None;
        return s.fail("stopped", "stopped after checking the controller, as requested".into(), None);
    }
    let Some(m) = mismatch else {
        s.cur_stage = None;
        s.reset_and_linger()?;
        return Ok(End::Done);
    };
    let st = &stages[m];
    // Recheck the entire approved snapshot. The part about to be written
    // is always the last one queried, including the old stage 2 bounds.
    if matches!(update.snapshot, Snapshot::Checked(_)) {
        for (part, &expected) in stages.iter().zip(&versions) {
            update.check_stop(s)?;
            if part.stage != st.stage && query_checked(s, part.stage, layout)? != expected {
                return s.fail("inconsistent-stages", format!("stage {} changed before the write", part.stage), None);
            }
        }
    }
    update.check_stop(s)?;
    if resume.is_none() && query_checked(s, st.stage, layout)? != versions[m] {
        return s.fail("inconsistent-stages", format!("stage {} changed before the write", st.stage), None);
    }
    s.cur_stage = Some(st.stage);
    on(Event::Info(format!("stage {} -> {}.{}.{}", st.stage, st.ver.0, st.ver.1, st.ver.2)));
    s.wait_quiet(PAUSE_BEFORE_REQUEST, None, "unexpected firmware traffic before BEGIN")?;
    if stop_requested() && !update.defer_stop() {
        return s.fail("stopped", "stopped before the next step, as requested".into(), None);
    }
    let status = s.begin(st)?;
    match status {
        0x00 => {
            s.wait_quiet(PAUSE_BEFORE_REQUEST, None, "unexpected firmware traffic after BEGIN")?;
            let total = st.data.len() / 0x1000;
            for i in 0..total {
                let pause = match s.block(st, i)? {
                    Block::Skipped => PAUSE_BEFORE_REQUEST,
                    Block::Written => PAUSE_AFTER_STATUS,
                };
                if s.pending_recheck { return s.fail("bad-reply", "unconfirmed block".into(), None); }
                on(Event::Block { stage: st.stage, done: i as u32 + 1, total: total as u32 });
                // Observe after notifying the caller, before the next hash or COMMIT.
                s.wait_quiet(pause, None, "unexpected firmware traffic after block reply")?;
            }
            if series { s.verify_stage(st)?; }
            if !s.commit()? { return not_in_progress(s); }
            s.reset_and_linger()?;
            Ok(End::Reboot { stage_index: m, flashed: true })
        }
        0x03 => {
            // BEGIN(4) can change the pad even before any DATA. Only the
            // immediately following scan can establish the pre-DATA zero.
            if series && st.stage == 4 && (versions == series::START || versions == series::RESTARTED_FOUR) {
                s.record_risk(State::StageBegun);
                update.series_four_restart = versions == series::START;
            }
            s.reset_and_linger()?;
            Ok(End::Reboot { stage_index: m, flashed: false })
        }
        0x04 => s.fail("component-in-use", format!("the controller says stage {} is in use right now (status 4)", st.stage), Some(4)),
        other => s.fail("begin-refused", format!("the controller refused to start stage {} (status {other})", st.stage), Some(other)),
    }
}

fn not_in_progress<L: Link, T>(s: &mut Session<L>) -> Result<T, String> {
    s.fail("not-in-progress", "controller reported no update in progress (status 9); refusing to restart the write".into(), Some(9))
}

/// A version answer that also has to be well formed; anything else is recorded as a bad reply.
fn query_checked<L: Link>(s: &mut Session<L>, stage: u32, layout: Option<bool>) -> Result<(u16, u16, u32), String> {
    s.cur_stage = Some(stage);
    let r = s.query_raw(stage)?;
    if let Some(done) = layout {
        if let Err(e) = series::check_partition(stage, &r, done) { return s.fail("inconsistent-stages", e, None); }
    } else if s.expected_id == Some(series::SERIES) {
        if let Err(e) = series::check_old_reply(stage, &r) { return s.fail("bad-reply", e, r.get(1).copied().filter(|&b| b != 0)); }
    }
    match parse_query_reply(&r, stage) {
        Some(v) => Ok(v),
        None => { let status = r.get(1).copied().filter(|&b| b != 0); s.fail("bad-reply", format!("unexpected reply when asking for stage {stage} ({})", image::hex(&r)), status) }
    }
}

fn refuse_approval(detail: &str) -> String {
    trace_reset();
    store_fault(WriteRisk::NONE.fault("inconsistent-stages", detail.into()));
    detail.into()
}

/// Recheck cancellation at the claim itself, after enumeration. Observation
/// of a read-only handback must happen after the claimed link is dropped.
pub(crate) trait UpdateConnections<L: Link> {
    fn open(&mut self, n: usize, defer_stop: bool) -> Result<L, String>;
    fn observed_disconnect(&mut self) {}
    fn wait_input(&mut self) -> Result<(), String>;
}

/// Non-Series hardware path: bind every session to the approved preflight
/// snapshot plus only the transitions acknowledged during this run.
pub fn run_update_checked<L: Link>(open: impl UpdateConnections<L>, stages: &[PlanStage], id: (u16, u16), versions: &[(u16, u16, u32)], on: &mut dyn FnMut(Event)) -> Result<Vec<Vec<Op>>, String> {
    if id == series::SERIES { return Err(refuse_approval("Series requires a pinned plan")); }
    if id != ONE_S { return Err(refuse_approval("no model-specific write policy for this controller")); }
    update_sessions(open, stages, Update::checked(id, stages, versions)?, on)
}

// Two-stage wire fixtures exercise session behavior, not One S plan approval.
#[cfg(test)]
pub(crate) fn run_synthetic_update<L: Link>(open: impl UpdateConnections<L>, stages: &[PlanStage], id: (u16, u16), versions: &[Version], on: &mut dyn FnMut(Event)) -> Result<Vec<Vec<Op>>, String> {
    assert_eq!(id, ONE_S);
    assert_eq!((stages.len(), versions.len()), (2, 2));
    assert!(matches!((stages[0].stage, stages[1].stage), (2, 4) | (4, 2)));
    let update = Update { id, snapshot: Snapshot::Checked(versions.to_vec()), flashed: vec![false; 2],
        shared_three: None, allow_zero_three: false, series_four_restart: false, just_committed: None, last_bcd: None };
    update_sessions(open, stages, update, on)
}

/// The approved tuple is in manifest order, from the same controller's preflight.
pub fn run_update_approved<L: Link>(open: impl UpdateConnections<L>, plan: &Plan, id: Option<(u16, u16)>, versions: &[(u16, u16, u32)], on: &mut dyn FnMut(Event)) -> Result<Vec<Vec<Op>>, String> {
    series::approve(id, plan, versions).map_err(refuse_approval)?;
    update_sessions(open, plan, Update::checked(series::SERIES, plan, versions)?, on)
}

/// On an error the reason is available from `last_fault()`.
fn update_sessions<L: Link>(mut connections: impl UpdateConnections<L>, stages: &[PlanStage], mut update: Update, on: &mut dyn FnMut(Event)) -> Result<Vec<Vec<Op>>, String> {
    let mut risk = WriteRisk::NONE;
    let mut logs = Vec::new();
    let mut rejects = 0u32;
    trace_reset();
    clear_fault();
    // Windows gives up after 10 rounds; one round per part plus its check, plus a few restarts the controller asks for
    let max_sessions = stages.len() * 2 + 4;
    for n in 0..max_sessions {
        if stop_requested() && !update.defer_stop() {
            let e = "stopped before the next step, as requested".to_string();
            trace_note(&format!("STOPPED: {e}"));
            store_fault(risk.fault("stopped", e.clone()));
            return Err(e);
        }
        let mut raw = match connections.open(n, update.defer_stop()) {
            Ok(l) => l,
            Err(e) => {
                trace_note(&format!("connection {} could not be opened: {e}", n + 1));
                let code = if e == STOP_BEFORE_CLAIM { "stopped" } else { "link-error" };
                store_fault(risk.fault(code, e.clone()));
                return Err(e);
            }
        };
        trace_note(&format!("connection {} open", n + 1));
        let mut link = Traced { inner: &mut raw };
        let mut session = Session::new(&mut link);
        session.risk = risk;
        let result = run_session(&mut session, stages, &mut update, on);
        // A refused/busy BEGIN can restore the previous risk state. Use
        // the attempt log, not Untouched, to prove this was only a read.
        let stopped_read = n == 0 && matches!(update.snapshot, Snapshot::Checked(_)) && stop_requested()
            && session.fault_code != Some("identity-mismatch")
            && !session.log.iter().any(|op| matches!(op, Op::Begin { .. }));
        let end = match result {
            Ok(end) if !stopped_read => end,
            outcome => {
                let completed = outcome.is_ok();
                let mut e = match outcome {
                    Ok(_) => session.fault("stopped", "stopped after checking the controller, as requested".into(), None),
                    Err(e) if session.fault_code.is_none() => session.fault(classify(&e), e, None),
                    Err(e) => e,
                };
                if stopped_read {
                    // A stop can arrive during the normal no-op reset. Observe
                    // input even on send failure, but never send another reset.
                    let reset_ok = if matches!(session.log.last(), Some(Op::Reset(_))) {
                        completed
                    } else if let Err(r) = session.reset_and_linger() {
                        e.push_str(&format!("; {r}"));
                        false
                    } else { true };
                    if session.reset_disconnected { connections.observed_disconnect(); }
                    drop(session);
                    drop(raw);
                    match connections.wait_input() {
                        Ok(()) if reset_ok => e.push_str("; gamepad input returned"),
                        Ok(()) => e.push_str("; gamepad input reappeared, but the reset was not confirmed"),
                        Err(r) => e.push_str(&format!("; restoration failed: {r}")),
                    }
                    if let Some(fault) = FAULT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                        fault.detail = e.clone();
                    }
                }
                trace_note(&format!("STOPPED: {e}"));
                return Err(e);
            }
        };
        risk = session.risk;
        if session.reset_disconnected { connections.observed_disconnect(); }
        if let End::Reboot { stage_index, flashed } = end {
            if !flashed {
                rejects += 1;
                if rejects > 3 {
                    return session.fail("restart-loop", "the controller keeps asking for a restart".into(), Some(3));
                }
            }
            update.reboot(stage_index, stages[stage_index].ver, flashed);
        }
        logs.push(session.log);
        if matches!(end, End::Done) { return Ok(logs); }
    }
    let e = format!("the update needed more than {max_sessions} rounds with the controller and was stopped");
    store_fault(risk.fault("too-many-sessions", e.clone()));
    Err(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::collections::VecDeque;

    mod transport;
    mod checked;

    // Packet-only simulations do not model a driver. Cancellation tests
    // that reach handback must explicitly supply an input observer.
    impl<L: Link, F: FnMut(usize) -> Result<L, String>> UpdateConnections<L> for F {
        fn open(&mut self, n: usize, _: bool) -> Result<L, String> { self(n) }
        fn wait_input(&mut self) -> Result<(), String> { panic!("missing input observer") }
    }

    // Replay the shorter historical One S sequence only in simulated tests.
    // Hardware sessions always require a preflight and query every component.
    fn run_update<L: Link>(open: impl FnMut(usize) -> Result<L, String>, stages: &[PlanStage], id: Option<(u16, u16)>, on: &mut dyn FnMut(Event)) -> Result<Vec<Vec<Op>>, String> {
        if id == Some(series::SERIES) { return Err(refuse_approval("Series updates require an approved preflight snapshot")); }
        let replay = Update { id: id.unwrap_or(ONE_S), snapshot: Snapshot::OneSReplay { resume: None }, flashed: vec![false; stages.len()],
            shared_three: None, allow_zero_three: false, series_four_restart: false, just_committed: None, last_bcd: None };
        update_sessions(open, stages, replay, on)
    }

    /// Simulated controller driven by the facts recorded in one captured session.
    struct Sim { out: VecDeque<Vec<u8>>, dseq: u8, f: Value, total: usize, rcvd: usize, since_ack: usize, window: usize, began: bool }

    impl Sim {
        fn new(f: &Value) -> Sim {
            let mut s = Sim { out: VecDeque::new(), dseq: 1, f: f.clone(), total: 0, rcvd: 0, since_ack: 0, window: 0, began: false };
            let mut ann = vec![0x02, 0x20, 0x08, 0x1c]; ann.resize(32, 0);
            s.out.push_back(ann);
            s
        }
        fn push_fw(&mut self, payload: &[u8]) {
            let mut p = vec![0x0c, 0x30, self.dseq, payload.len() as u8];
            p.extend_from_slice(payload);
            self.dseq = self.dseq.wrapping_add(1);
            self.out.push_back(p);
        }
        fn push_ack(&mut self, seq: u8, recv: u16, window: u16) {
            let mut p = vec![0x01, 0x20, seq, 0x09, 0x00, 0x0c, 0x20];
            p.extend_from_slice(&recv.to_le_bytes());
            p.extend_from_slice(&[0, 0]);
            p.extend_from_slice(&window.to_le_bytes());
            self.out.push_back(p);
        }
    }

    impl Link for Sim {
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            match (p[0], p[1]) {
                (0x05, _) | (0x0d, _) | (0x01, _) | (0x0a, _) => {}
                (0x0c, 0x30) => {
                    let len = p[3] as usize;
                    let pl = &p[4..4 + len];
                    self.push_ack(p[2], len as u16, 0);
                    match pl[0] {
                        0x00 => { let mut r = vec![0x00, 0x00, 0x02, 0x00, 0x5e, 0x04, 0xea, 0x02]; r.resize(14, 0); self.push_fw(&r) }
                        0x01 => {
                            let stage = u32::from_le_bytes(pl[1..5].try_into().unwrap());
                            let v = self.f["versions"][stage.to_string()].as_array().unwrap_or_else(|| panic!("fixture has no version for stage {stage}")).clone();
                            let mut r = vec![0x01, 0x00];
                            r.extend_from_slice(&stage.to_le_bytes());
                            r.extend_from_slice(&(v[0].as_u64().unwrap() as u16).to_le_bytes());
                            r.extend_from_slice(&(v[1].as_u64().unwrap() as u16).to_le_bytes());
                            r.extend_from_slice(&(v[2].as_u64().unwrap() as u32).to_le_bytes());
                            self.push_fw(&r)
                        }
                        0x02 => { self.began = true; let st = self.f["begin_status"].as_u64().expect("fixture has no begin status") as u8; self.push_fw(&[0x02, st]) }
                        0x03 => {
                            let addr = u32::from_le_bytes(pl[1..5].try_into().unwrap());
                            let h = self.f["sha1"][format!("{addr:x}")].as_str().unwrap_or_else(|| panic!("fixture has no sha1 for {addr:x}")).to_string();
                            let mut r = vec![0x03, 0x00];
                            for i in 0..20 { r.push(u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap()); }
                            self.push_fw(&r)
                        }
                        0x05 => self.push_fw(&[0x05, 0x03]),
                        x => panic!("host sent unknown firmware op {x:02x}"),
                    }
                }
                (0x0c, f) if f & 0xe0 == 0xa0 || f & 0xf0 == 0xf0 => {
                    let (len, off) = if p[3] & 0x80 != 0 && p[4] == 0 { ((p[3] & 0x7f) as usize, p[5] as usize) }
                                     else { (p[3] as usize, ((p[4] & 0x7f) as usize) | ((p[5] as usize) << 7)) };
                    if f & 0xf0 == 0xf0 {
                        self.total = off;
                        self.rcvd = len;
                        self.window = 512.min(self.total - len);
                        self.since_ack = 0;
                        self.push_ack(p[2], len as u16, self.window as u16);
                    } else if len == 0 {
                        assert_eq!(off, self.total, "final chunk must carry the total length");
                        assert_eq!(self.rcvd, self.total, "final chunk sent before all data was acknowledged");
                        self.push_fw(&[0x04, 0x00]);
                    } else {
                        assert_eq!(off, self.rcvd, "chunks must be contiguous");
                        self.rcvd += len;
                        self.since_ack += len;
                        if f & 0xf0 == 0xb0 {
                            assert_eq!(self.since_ack, self.window, "host must send exactly the window the device opened");
                            self.window = 512.min(self.total - self.rcvd);
                            self.since_ack = 0;
                            self.push_ack(p[2], self.rcvd as u16, self.window as u16);
                        }
                    }
                }
                _ => panic!("host sent an unexpected packet {}", image::hex(p)),
            }
            Ok(())
        }
        fn recv(&mut self, _t: Duration) -> Result<Option<Vec<u8>>, String> { Ok(self.out.pop_front()) }
    }

    /// A controller that answers the info request and every version question, and records what it was sent.
    struct Dummy { out: VecDeque<Vec<u8>>, seen: Vec<Vec<u8>>, ver: (u16, u16, u32), silent: bool }
    impl Link for Dummy {
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            self.seen.push(p.to_vec());
            if p[0] == 0x0c && p[1] == 0x30 && !self.silent {
                let pl = &p[4..4 + p[3] as usize];
                let mut r = match pl[0] {
                    0x00 => vec![0x00, 0x00, 0x02, 0x00],
                    0x01 => { let mut r = vec![0x01, 0x00]; r.extend_from_slice(&pl[1..5]); r.extend_from_slice(&self.ver.0.to_le_bytes()); r.extend_from_slice(&self.ver.1.to_le_bytes()); r.extend_from_slice(&self.ver.2.to_le_bytes()); r }
                    x => panic!("probe must never send firmware op {x:02x}"),
                };
                r.resize(r.len().max(14), 0);
                self.out.push_back(vec![1, 0x20, p[2], 9, 0, 0x0c, 0x20, p[3], 0, 0, 0, 0, 0]);
                let seq = self.seen.iter().filter(|p| p[0] == 0x0c).count() as u8;
                let mut m = vec![0x0c, 0x30, seq, r.len() as u8]; m.extend_from_slice(&r);
                self.out.push_back(m);
            }
            Ok(())
        }
        fn recv(&mut self, _t: Duration) -> Result<Option<Vec<u8>>, String> { Ok(self.out.pop_front()) }
    }

    fn two_stage_plan(data: &[u8]) -> Vec<PlanStage<'_>> {
        vec![PlanStage { stage: 2, addr: 0x1000, len: 0x1000, ver: (5, 23, 6), data }, PlanStage { stage: 4, addr: 0x2000, len: 0x1000, ver: (5, 23, 6), data }]
    }

    #[test]
    fn probe_reads_versions_and_writes_nothing() {
        let blob = vec![0u8; 0x1000];
        let mut d = Dummy { out: VecDeque::from(vec![vec![0x02, 0x20, 0x08, 0x04, 0, 0, 0, 0]]), seen: vec![], ver: (5, 23, 6), silent: false };
        let r = probe_session(&mut d, &two_stage_plan(&blob), &mut |_| {}).unwrap();
        assert!(r.error.is_none());
        assert_eq!(r.stages.len(), 2);
        assert!(r.stages.iter().all(|s| s.ver == Some((5, 23, 6))));
        // only power, LED, timestamp, info and version questions were ever sent
        for p in &d.seen { assert!(matches!((p[0], p[1]), (0x05, _) | (0x0a, _) | (0x0d, _) | (0x01, _) | (0x0c, 0x30)), "unexpected packet {}", image::hex(p)); }
        assert!(!d.seen.iter().any(|p| p[0] == 0x05 && p[4] == 0x07), "probe must not reset the controller");
    }

    #[test]
    fn reading_the_current_version_without_a_file_sends_only_questions() {
        // the app's "what is this controller running" read uses empty stages: it must still be questions only
        let mut d = Dummy { out: VecDeque::from(vec![vec![0x02, 0x20, 0x08, 0x04, 0, 0, 0, 0]]), seen: vec![], ver: (5, 23, 6), silent: false };
        let plan = vec![PlanStage { stage: 2, addr: 0, len: 0, ver: (5, 23, 0), data: &[] }, PlanStage { stage: 3, addr: 0, len: 0, ver: (5, 23, 0), data: &[] }];
        let r = probe_session(&mut d, &plan, &mut |_| {}).unwrap();
        assert!(r.error.is_none());
        assert_eq!(r.stages.iter().map(|s| (s.stage, s.ver)).collect::<Vec<_>>(), vec![(2, Some((5, 23, 6))), (3, Some((5, 23, 6)))]);
        for p in &d.seen { assert!(matches!((p[0], p[1]), (0x05, _) | (0x0a, _) | (0x0d, _) | (0x01, _) | (0x0c, 0x30)), "unexpected packet {}", image::hex(p)); }
        assert!(!d.seen.iter().any(|p| p[0] == 0x05 && p[4] == 0x07));
    }

    #[test]
    fn a_read_that_ends_with_restart_asks_questions_then_sends_only_the_power_reset() {
        let blob = vec![0u8; 0x1000];
        let mut d = Dummy { out: VecDeque::from(vec![vec![0x02, 0x20, 0x08, 0x04, 0, 0, 0, 0]]), seen: vec![], ver: (5, 23, 6), silent: false };
        let r = probe_session_reset(&mut d, &two_stage_plan(&blob), true, &mut |_| {}).unwrap();
        assert!(r.error.is_none());
        assert_eq!(r.stages.len(), 2);
        let resets: Vec<usize> = d.seen.iter().enumerate().filter(|(_, p)| p[0] == 0x05 && p[4] == 0x07).map(|(i, _)| i).collect();
        assert_eq!(resets.len(), 1, "exactly one power reset");
        assert_eq!(resets[0], d.seen.len() - 1, "the reset is the last thing sent");
        for p in &d.seen { assert!(matches!((p[0], p[1]), (0x05, _) | (0x0a, _) | (0x0d, _) | (0x01, _) | (0x0c, 0x30)), "unexpected packet {}", image::hex(p)); }
    }

    #[test]
    fn handing_back_sends_only_power_on_and_the_power_reset() {
        let blob = vec![0u8; 0x1000];
        let mut d = Dummy { out: VecDeque::new(), seen: vec![], ver: (5, 23, 6), silent: false };
        hand_back(&mut d, &two_stage_plan(&blob)).unwrap();
        assert!(d.seen.iter().all(|p| p[0] == 0x05), "only power packets");
        assert!(d.seen.last().map_or(false, |p| p[4] == 0x07), "ends with the reset");
    }

    #[test]
    fn info_reply_must_be_ok_and_name_the_same_model() {
        let good = [0x00, 0x00, 0x02, 0x00, 0x5e, 0x04, 0x12, 0x0b, 0x00, 0x10];
        assert!(check_info(&good, Some((0x045e, 0x0b12))).is_ok());
        assert!(check_info(&good, None).is_ok());
        assert!(check_info(&good, Some((0x045e, 0x02ea))).is_err(), "a different model must be refused");
        assert!(check_info(&[0x00], None).is_err());
        assert!(check_info(&[0x00, 0x01, 0, 0, 0x5e, 0x04, 0x12, 0x0b], None).is_err());
        assert!(check_info(&[0x00, 0x00, 0x02], Some((0x045e, 0x0b12))).is_err());
        assert!(check_info(&[0x01, 0x00, 0x02, 0x00, 0x5e, 0x04, 0x12, 0x0b], None).is_err());
    }

    #[test]
    fn probe_reports_a_silent_controller_instead_of_failing() {
        let blob = vec![0u8; 0x1000];
        let mut d = Dummy { out: VecDeque::from(vec![vec![0x02, 0x20, 0x08, 0x04, 0, 0, 0, 0]]), seen: vec![], ver: (0, 0, 0), silent: true };
        let r = probe_session(&mut d, &two_stage_plan(&blob), &mut |_| {}).unwrap();
        assert!(r.error.is_some());
        assert!(r.info.is_none() && r.stages.is_empty());
    }

    #[test]
    fn query_reply_must_echo_the_stage() {
        let mut r = vec![0x01, 0x00, 4, 0, 0, 0, 5, 0, 23, 0, 6, 0, 0, 0];
        assert_eq!(parse_query_reply(&r, 4), Some((5, 23, 6)));
        assert_eq!(parse_query_reply(&r, 3), None);
        r.truncate(10);
        assert_eq!(parse_query_reply(&r, 4), None);
    }

    #[test]
    fn host_timestamps_only_for_the_old_three_point_x_images() {
        let blob = vec![0u8; 0x1000];
        let old = vec![PlanStage { stage: 2, addr: 0x1000, len: 0x1000, ver: (3, 1, 1221), data: &blob }];
        assert!(timestamps_wanted(&old));
        assert!(!timestamps_wanted(&two_stage_plan(&blob)));
        assert!(!timestamps_wanted(&[PlanStage { stage: 4, addr: 0x2000, len: 0x1000, ver: (5, 13, 328), data: &blob }]));
        // a probe of a 5.x plan sends no clock message at all; a probe of a 3.x plan sends exactly one
        let mk = || Dummy { out: VecDeque::from(vec![vec![0x02, 0x20, 0x08, 0x04, 0, 0, 0, 0]]), seen: vec![], ver: (5, 23, 6), silent: false };
        let mut d = mk();
        probe_session(&mut d, &two_stage_plan(&blob), &mut |_| {}).unwrap();
        assert!(!d.seen.iter().any(|p| p[0] == 0x0d), "no clock message on a 5.x write");
        let mut d = mk();
        probe_session(&mut d, &old, &mut |_| {}).unwrap();
        assert_eq!(d.seen.iter().filter(|p| p[0] == 0x0d).count(), 1);
    }

    #[test]
    fn the_trace_records_both_directions_and_notes() {
        let _g = guard();
        let blob = vec![0u8; 0x1000];
        trace_reset();
        let mut d = Dummy { out: VecDeque::from(vec![vec![0x02, 0x20, 0x08, 0x04, 0, 0, 0, 0]]), seen: vec![], ver: (5, 23, 6), silent: false };
        {
            let mut t = Traced { inner: &mut d };
            probe_session(&mut t, &two_stage_plan(&blob), &mut |_| {}).unwrap();
        }
        trace_note("note one");
        let text = trace_text();
        assert!(text.contains(" > 0c30"), "host packets are recorded");
        assert!(text.contains(" < 0c30"), "controller packets are recorded");
        assert!(text.contains("# note one"));
    }

    /// A controller that silently keeps its old firmware must never be written to twice.
    #[test]
    #[ignore = "requires CRET 3.1.1221 in XPADZAP_FW_DIR"]
    fn a_stage_that_was_already_written_is_not_written_again() {
        let _g = guard();
        let dir = std::env::var("XPADZAP_FW_DIR").expect("set XPADZAP_FW_DIR");
        let fx: Value = serde_json::from_str(include_str!("../tests/golden/sessions.json")).unwrap();
        let name = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.starts_with("CRET_045E_02EA_v_3_1_1221_0_h_")).expect("firmware file missing");
        let data = std::fs::read(std::path::Path::new(&dir).join(&name)).unwrap();
        let stages = plan(&data).unwrap();
        let sessions = fx["down"]["sessions"].as_array().unwrap();
        let mut sim = Sim::new(&sessions[0]);
        let mut update = Update::checked(ONE_S, &stages, &stages.iter().map(|s| s.ver).collect::<Vec<_>>()).unwrap();
        update.flashed.fill(true);
        let r = run_session(&mut Session::new(&mut sim), &stages, &mut update, &mut |_| {});
        assert!(r.is_err() && r.err().unwrap().contains("still differs"));
        assert!(!sim.began, "nothing may be written when a stage was already written once");
    }

    /// Replay the two One S captures, including query order and byte-identical block data.
    #[test]
    #[ignore = "requires CRET 3.1.1221 and 5.23.6 in XPADZAP_FW_DIR"]
    fn replays_captured_runs() {
        let _g = guard();
        let dir = std::env::var("XPADZAP_FW_DIR").expect("set XPADZAP_FW_DIR");
        let fx: Value = serde_json::from_str(include_str!("../tests/golden/sessions.json")).unwrap();
        for (run, ver) in [("down", "3_1_1221"), ("up", "5_23_6")] {
            let name = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned())
                .find(|n| n.starts_with(&format!("CRET_045E_02EA_v_{ver}_0_h_"))).expect("firmware file missing");
            let data = std::fs::read(std::path::Path::new(&dir).join(&name)).unwrap();
            assert_eq!(image::sha256(&data), image::expected_sha256_from_name(&name).unwrap(), "firmware file is damaged");
            let stages = plan(&data).unwrap();
            let sessions = fx[run]["sessions"].as_array().unwrap();
            let source: Vec<Version> = stages.iter().map(|s| serde_json::from_value(sessions[0]["versions"][s.stage.to_string()].clone()).unwrap()).collect();
            assert!(known_one_s_pair(&stages, &source), "checked approval must recognize the captured {run} source and image");
            let logs = run_update(|n| Ok(Sim::new(&sessions[n])), &stages, None, &mut |_| {}).unwrap();
            assert_eq!(logs.len(), sessions.len(), "{run}: number of sessions");
            for (i, (log, want)) in logs.iter().zip(sessions).enumerate() {
                let got: Vec<String> = log.iter().map(|o| o.to_string()).collect();
                let exp: Vec<String> = want["expected"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
                assert_eq!(got.len(), exp.len(), "{run} session {i}: number of operations");
                for (k, (g, e)) in got.iter().zip(&exp).enumerate() { assert_eq!(g, e, "{run} session {i} op {k}"); }
            }
        }
    }

    // ---- fault handling: a controller simulated from scratch, with switches for every kind of misbehaviour ----

    /// The trace and the last-fault slot are process-wide, so tests that use them take turns.
    pub(super) fn guard() -> std::sync::MutexGuard<'static, ()> {
        static G: std::sync::Mutex<()> = std::sync::Mutex::new(());
        G.lock().unwrap_or_else(|e| e.into_inner())
    }

    // Hold guard() while using the process-wide stop flag, even on assertion failure.
    struct StopRequest;
    impl StopRequest {
        fn request(&self) { STOP.store(true, std::sync::atomic::Ordering::SeqCst); }
    }
    impl Drop for StopRequest {
        fn drop(&mut self) { STOP.store(false, std::sync::atomic::Ordering::SeqCst); }
    }

    #[derive(Clone)]
    struct Knobs {
        begin: u8,
        hash: Option<u8>,        // status instead of a hash for every request
        data: u8,                // status after each block
        commit: [u8; 2],
        keeps: bool,             // does the controller really keep what was committed?
        stray: bool,             // a reply to some other command arrives before every real reply
        die_after_blocks: Option<u32>, // stops answering after this many written blocks
        unknown_begin_once: bool, // answers the first begin with status 3 (restart first)
        not_in_progress_at_block: Option<u32>, // status 9 on the n-th block write, once
    }
    impl Knobs { fn ok() -> Knobs { Knobs { begin: 0, hash: None, data: 0, commit: [0x05, 0x03], keeps: true, stray: false, die_after_blocks: None, unknown_begin_once: false, not_in_progress_at_block: None } } }

    pub(super) mod merl;

    struct Dev { id: (u16, u16), ver: std::collections::HashMap<u32, (u16, u16, u32)>, pending: Option<(u32, (u16, u16, u32))>, written: u32, begins: u32, k: Knobs,
                 memory: std::collections::HashMap<u32, Vec<u8>>, resets: u32 }
    struct Fake { dev: std::rc::Rc<std::cell::RefCell<Dev>>, bcd: Option<u16>, out: VecDeque<Vec<u8>>, dseq: u8, total: usize, payload: Vec<u8>, last_addr: u32 }

    fn fake_dev(stages: &[PlanStage], old: (u16, u16, u32), k: Knobs) -> std::rc::Rc<std::cell::RefCell<Dev>> {
        // The simulated flash holds only bytes actually received over the Link.
        std::rc::Rc::new(std::cell::RefCell::new(Dev { id: (0x045e, 0x02ea), ver: stages.iter().map(|s| (s.stage, old)).collect(), pending: None, written: 0, begins: 0, k, memory: Default::default(), resets: 0 }))
    }
    impl Fake {
        fn open(dev: &std::rc::Rc<std::cell::RefCell<Dev>>) -> Fake {
            let mut ann = vec![0x02, 0x20, 0x08, 0x1c]; ann.resize(32, 0);
            dev.borrow_mut().pending = None;
            let bcd = dev.borrow().ver.get(&2).map(|&(major, minor, _)| (major << 8) | minor);
            Fake { dev: dev.clone(), bcd, out: VecDeque::from(vec![ann]), dseq: 1, total: 0, payload: Vec::new(), last_addr: 0 }
        }
        fn reply(&mut self, payload: &[u8]) {
            if self.dev.borrow().k.die_after_blocks.map_or(false, |n| self.dev.borrow().written >= n) { return; }
            if self.dev.borrow().k.stray {
                let mut p = vec![0x0c, 0x30, self.dseq, 3, 0x7f, 0x00, 0x00];
                self.dseq = self.dseq.wrapping_add(1);
                p.truncate(7); self.out.push_back(p);
            }
            if self.dseq == 0 && self.dev.borrow().id == series::SERIES { self.dseq = 1; }
            let mut p = vec![0x0c, 0x30, self.dseq, payload.len() as u8];
            p.extend_from_slice(payload);
            self.dseq = self.dseq.wrapping_add(1);
            self.out.push_back(p);
        }
        fn ack(&mut self, seq: u8, recv: u16, window: u16) {
            let mut p = vec![0x01, 0x20, seq, 0x09, 0x00, 0x0c, 0x20];
            p.extend_from_slice(&recv.to_le_bytes());
            p.extend_from_slice(&[0, 0]);
            p.extend_from_slice(&window.to_le_bytes());
            self.out.push_back(p);
        }
    }
    impl Link for Fake {
        fn usb_bcd(&self) -> Option<u16> { self.bcd }
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            match (p[0], p[1]) {
                (0x05, _) => { if p.len() > 4 && p[4] == 0x07 { self.dev.borrow_mut().resets += 1; } }
                (0x0d, _) | (0x01, _) | (0x0a, _) => {}
                (0x0c, 0x30) => {
                    let len = p[3] as usize;
                    let pl = p[4..4 + len].to_vec();
                    self.ack(p[2], len as u16, 0);
                    match pl[0] {
                        0x00 => {
                            let (vid, pid) = self.dev.borrow().id;
                            let mut r = vec![0, 0, 2, 0];
                            r.extend_from_slice(&vid.to_le_bytes());
                            r.extend_from_slice(&pid.to_le_bytes());
                            if (vid, pid) == series::SERIES {
                                r.extend_from_slice(&4096u32.to_le_bytes());
                                r.resize(60, 0);
                            } else { r.resize(14, 0); }
                            self.reply(&r)
                        }
                        0x01 => {
                            let stage = u32::from_le_bytes(pl[1..5].try_into().unwrap());
                            let v = self.dev.borrow().ver[&stage];
                            let mut r = vec![0x01, 0x00];
                            r.extend_from_slice(&stage.to_le_bytes());
                            r.extend_from_slice(&v.0.to_le_bytes()); r.extend_from_slice(&v.1.to_le_bytes()); r.extend_from_slice(&v.2.to_le_bytes());
                            self.reply(&r)
                        }
                        0x02 => {
                            let stage = u32::from_le_bytes(pl[1..5].try_into().unwrap());
                            let ver = (u16::from_le_bytes([pl[13], pl[14]]), u16::from_le_bytes([pl[15], pl[16]]), u32::from_le_bytes([pl[17], pl[18], pl[19], pl[20]]));
                            let st = { let mut d = self.dev.borrow_mut(); d.begins += 1;
                                if d.k.unknown_begin_once && d.begins == 1 { 3 } else { if d.k.begin == 0 { d.pending = Some((stage, ver)); } d.k.begin } };
                            self.reply(&[0x02, st])
                        }
                        0x03 => {
                            let addr = u32::from_le_bytes(pl[1..5].try_into().unwrap());
                            self.last_addr = addr;
                            let forced = self.dev.borrow().k.hash;
                            if let Some(h) = forced { self.reply(&[0x03, h]); return Ok(()); }
                            let d = self.dev.borrow();
                            let block = d.memory.get(&addr).cloned().unwrap_or_else(|| vec![0xffu8; 0x1000]);
                            drop(d);
                            let mut r = vec![0x03, 0x00]; r.extend_from_slice(&sha1_of(&block)); self.reply(&r)
                        }
                        0x05 => {
                            let (reply, apply) = { let d = self.dev.borrow(); (d.k.commit, d.k.keeps && d.k.commit == [0x05, 0x03]) };
                            if apply { let mut d = self.dev.borrow_mut(); if let Some((st, v)) = d.pending.take() { d.ver.insert(st, v); } }
                            self.reply(&reply)
                        }
                        x => panic!("host sent unknown firmware op {x:02x}"),
                    }
                }
                (0x0c, f) if f & 0xe0 == 0xa0 || f & 0xf0 == 0xf0 => {
                    let (len, off) = if p[3] & 0x80 != 0 && p[4] == 0 { ((p[3] & 0x7f) as usize, p[5] as usize) }
                                     else { (p[3] as usize, ((p[4] & 0x7f) as usize) | ((p[5] as usize) << 7)) };
                    if f & 0xf0 == 0xf0 {
                        self.total = off;
                        assert_eq!(self.total, 4104);
                        self.payload.clear();
                    } else {
                        assert_eq!(off, self.payload.len());
                    }
                    assert_eq!(p.len(), 6 + len);
                    self.payload.extend_from_slice(&p[6..]);
                    let got = self.payload.len();
                    if len == 0 {
                        assert_eq!(got, self.total);
                        assert_eq!(self.payload[..4], 4u32.to_le_bytes());
                        assert_eq!(self.payload[4..8], self.last_addr.to_le_bytes());
                        let status = {
                            let mut d = self.dev.borrow_mut(); d.written += 1;
                            if d.k.not_in_progress_at_block == Some(d.written) { d.k.not_in_progress_at_block = None; 9 }
                            else {
                                if d.k.data == 0 { d.memory.insert(self.last_addr, self.payload[8..].to_vec()); }
                                d.k.data
                            }
                        };
                        self.reply(&[0x04, status]);
                    } else if matches!(f, gip::FLAG_FIRST | gip::FLAG_LAST) {
                        self.ack(p[2], got as u16, 512.min(self.total - got) as u16);
                    }
                }
                _ => panic!("host sent an unexpected packet {}", image::hex(p)),
            }
            Ok(())
        }
        fn recv(&mut self, _t: Duration) -> Result<Option<Vec<u8>>, String> { Ok(self.out.pop_front()) }
    }

    /// Two stages of two blocks each; the controller starts at 5.0.0 and the image is 5.23.6.
    fn synthetic() -> (Vec<u8>, Vec<u8>) {
        let a: Vec<u8> = (0..0x2000u32).map(|i| (i % 251) as u8).collect();
        let b: Vec<u8> = (0..0x2000u32).map(|i| (i % 241) as u8).collect();
        (a, b)
    }
    fn fplan<'a>(a: &'a [u8], b: &'a [u8]) -> Vec<PlanStage<'a>> {
        vec![PlanStage { stage: 2, addr: 0x1000_5000, len: 0x2000, ver: (5, 23, 6), data: a }, PlanStage { stage: 4, addr: 0x1002_7000, len: 0x2000, ver: (5, 23, 6), data: b }]
    }
    fn run(k: Knobs) -> (Result<Vec<Vec<Op>>, String>, std::rc::Rc<std::cell::RefCell<Dev>>) {
        let (a, b) = synthetic();
        let stages = fplan(&a, &b);
        let dev = fake_dev(&stages, (5, 0, 0), k);
        let d2 = dev.clone();
        let r = run_synthetic_update(|_| Ok(Fake::open(&d2)), &stages, ONE_S, &[(5, 0, 0); 2], &mut |_| {});
        (r, dev)
    }

    #[test]
    fn a_healthy_controller_is_updated_and_no_fault_is_left_behind() {
        let _g = guard();
        let (r, dev) = run(Knobs::ok());
        assert!(r.is_ok(), "{r:?}");
        assert!(last_fault().is_none());
        assert_eq!(dev.borrow().written, 4);
        assert!(dev.borrow().ver.values().all(|v| *v == (5, 23, 6)));
    }

    #[test]
    fn changed_source_after_confirmation_cannot_begin() {
        let _g = guard();
        let (a, b) = synthetic();
        let stages = fplan(&a, &b);
        let dev = fake_dev(&stages, (5, 0, 2), Knobs::ok());
        let result = run_synthetic_update(|_| Ok(Fake::open(&dev)), &stages, (0x045e, 0x02ea), &[(5, 0, 1); 2], &mut |_| {});
        assert!(result.unwrap_err().contains("changed since preflight"));
        assert_eq!(dev.borrow().begins, 0);
    }

    #[test]
    fn stray_replies_to_other_commands_are_ignored_like_windows_does() {
        let _g = guard();
        let (r, dev) = run(Knobs { stray: true, ..Knobs::ok() });
        assert!(r.is_ok(), "{r:?}");
        assert!(dev.borrow().ver.values().all(|v| *v == (5, 23, 6)));
        assert!(trace_text().contains("ignored a message"));
    }

    #[test]
    fn begin_status_4_stops_cleanly_before_anything_is_written() {
        let _g = guard();
        let (r, dev) = run(Knobs { begin: 4, ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.state, f.status, f.stage), ("component-in-use", State::Untouched, Some(4), Some(2)));
        assert_eq!(dev.borrow().written, 0);
        assert!(f.advice().contains("Stop."));
    }

    #[test]
    fn an_unknown_begin_status_stops_cleanly_and_is_named() {
        let _g = guard();
        let (r, dev) = run(Knobs { begin: 21, ..Knobs::ok() });
        assert!(r.unwrap_err().contains("status 21"));
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.status, f.state), ("begin-refused", Some(21), State::Untouched));
        assert_eq!(dev.borrow().written, 0);
        assert_eq!(f.json()["status"], 21);
    }

    #[test]
    fn begin_status_3_restarts_the_controller_and_goes_on() {
        let _g = guard();
        let (r, dev) = run(Knobs { unknown_begin_once: true, ..Knobs::ok() });
        assert!(r.is_ok(), "{r:?}");
        assert!(dev.borrow().resets >= 1);
        assert!(dev.borrow().ver.values().all(|v| *v == (5, 23, 6)));
    }

    #[test]
    fn status_9_in_the_middle_of_a_write_never_restarts_or_resends() {
        let _g = guard();
        let (r, dev) = run(Knobs { not_in_progress_at_block: Some(2), ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.status, f.state, f.block_addr), ("not-in-progress", Some(9), State::StagePartial, Some(0x1000_6000)));
        let d = dev.borrow();
        assert_eq!((d.begins, d.written, d.resets), (1, 2, 0));
        assert!(d.ver.values().all(|v| *v == (5, 0, 0)));
    }

    #[test]
    fn status_9_after_data_preserves_partial_write_even_if_versions_now_match() {
        let _g = guard();
        let (a, b) = synthetic();
        let stages = fplan(&a, &b);
        for during_hash in [true, false] {
            let dev = fake_dev(&stages, (5, 0, 0), Knobs::ok());
            let r = run_synthetic_update(|n| {
                assert_eq!(n, 0, "the update must not even attempt a restart");
                Ok(Fake::open(&dev))
            }, &stages, ONE_S, &[(5, 0, 0); 2], &mut |event| {
                if let Event::Block { done: 1, .. } = event {
                    let mut d = dev.borrow_mut();
                    for st in &stages { d.ver.insert(st.stage, st.ver); }
                    if during_hash { d.k.hash = Some(9); } else { d.k.data = 9; }
                }
            });
            assert!(r.is_err());
            let f = last_fault().unwrap();
            assert_eq!((f.code, f.status, f.state, f.stage), ("not-in-progress", Some(9), State::StagePartial, Some(2)));
            assert_eq!(f.json()["controller_state"], "part-partially-written");
            assert!(f.advice().contains("Stop."));
            let d = dev.borrow();
            assert_eq!(d.memory[&stages[0].addr], a[..4096]);
            assert_eq!((d.resets, d.written), (0, if during_hash { 1 } else { 2 }));
        }
    }

    #[test]
    fn commit_outcome_is_uncertain_even_if_every_block_was_skipped() {
        let _g = guard();
        let (a, b) = synthetic();
        let stages = fplan(&a, &b);
        let dev = fake_dev(&stages, (5, 0, 0), Knobs { commit: [5, 9], ..Knobs::ok() });
        for (i, block) in a.chunks_exact(4096).enumerate() {
            dev.borrow_mut().memory.insert(stages[0].addr + i as u32 * 4096, block.to_vec());
        }
        let r = run_synthetic_update(|n| {
            assert_eq!(n, 0, "no restart after an uncertain commit");
            Ok(Fake::open(&dev))
        }, &stages, ONE_S, &[(5, 0, 0); 2], &mut |event| {
            if let Event::Block { done: 2, .. } = event {
                for st in &stages { dev.borrow_mut().ver.insert(st.stage, st.ver); }
            }
        });
        assert!(r.is_err());
        let d = dev.borrow();
        assert_eq!((d.written, d.resets), (0, 0));
        assert!(stages.iter().all(|s| d.ver[&s.stage] == s.ver));
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.status, f.state), ("not-in-progress", Some(9), State::CommitUncertain));
    }

    #[test]
    fn a_refused_block_stops_and_says_the_write_is_partial() {
        let _g = guard();
        let (r, _dev) = run(Knobs { data: 5, ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.status, f.state, f.stage), ("block-rejected", Some(5), State::StagePartial, Some(2)));
        assert_eq!(f.block_addr, Some(0x1000_5000));
        assert!(f.advice().contains("Microsoft's Xbox Accessories app"));
    }

    #[test]
    fn a_hash_refusal_is_named_and_nothing_is_written() {
        let _g = guard();
        let (r, dev) = run(Knobs { hash: Some(21), ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.status, f.state), ("hash-refused", Some(21), State::StageBegun));
        assert_eq!(dev.borrow().written, 0);
    }

    #[test]
    fn an_unknown_commit_reply_keeps_the_outcome_uncertain() {
        let _g = guard();
        let (r, _dev) = run(Knobs { commit: [0x05, 0x15], ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.status), ("commit-unexpected", Some(0x15)));
        assert_eq!(f.state, State::CommitUncertain);
    }

    #[test]
    fn a_controller_that_stops_answering_mid_write_is_reported_with_its_position() {
        let _g = guard();
        let (r, _dev) = run(Knobs { die_after_blocks: Some(1), ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.state, f.stage), ("no-answer", State::StagePartial, Some(2)));
        assert_eq!(f.block_addr, Some(0x1000_5000)); // the answer to the first block never came
    }

    #[test]
    fn a_controller_that_does_not_keep_the_write_is_not_written_twice() {
        let _g = guard();
        let (r, dev) = run(Knobs { keeps: false, ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!(f.code, "not-kept");
        assert_eq!(dev.borrow().begins, 1, "the stage must not be started a second time");
    }

    #[test]
    fn a_controller_that_always_asks_for_a_restart_is_given_up_on() {
        let _g = guard();
        let (a, b) = synthetic();
        let stages = fplan(&a, &b);
        let dev = fake_dev(&stages, (5, 0, 0), Knobs::ok());
        dev.borrow_mut().k.begin = 3;
        let d2 = dev.clone();
        let r = run_update(|_| Ok(Fake::open(&d2)), &stages, None, &mut |_| {});
        assert!(r.is_err());
        assert_eq!(last_fault().unwrap().code, "restart-loop");
        assert_eq!(dev.borrow().written, 0);
    }

    #[test]
    fn a_different_model_is_refused_before_anything_else_happens() {
        let _g = guard();
        let (a, b) = synthetic();
        let stages = fplan(&a, &b);
        let dev = fake_dev(&stages, (5, 0, 0), Knobs::ok());
        let d2 = dev.clone();
        let r = run_update(|_| Ok(Fake::open(&d2)), &stages, Some((0x045e, 0x0b00)), &mut |_| {}); // fake says 02ea
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.state), ("identity-mismatch", State::Untouched));
        assert_eq!(dev.borrow().begins, 0);
    }

    #[test]
    fn a_link_that_cannot_be_opened_is_a_fault_too() {
        let _g = guard();
        let (a, b) = synthetic();
        let stages = fplan(&a, &b);
        let r = run_update(|_| -> Result<Fake, String> { Err("no such device".into()) }, &stages, None, &mut |_| {});
        assert!(r.is_err());
        assert_eq!(last_fault().unwrap().code, "link-error");
    }

    #[test]
    fn every_fault_instructs_the_user_to_stop_without_recommending_a_retry() {
        for state in [State::Untouched, State::EarlierStagesDone, State::StageBegun, State::StagePartial, State::CommitUncertain, State::StageCommitted] {
            for code in ["no-answer", "data-stalled", "link-error", "bad-reply", "identity-mismatch", "begin-refused", "component-in-use", "hash-refused", "block-rejected", "commit-unexpected", "not-kept", "restart-loop", "too-many-sessions", "stopped", "not-in-progress", "inconsistent-stages", "verify-failed"] {
                let f = Fault { code, detail: String::new(), stage: None, block_addr: None, status: None, state };
                let a = f.advice();
                assert!(a.len() > 40 && a.ends_with('.'), "{code}/{state:?}");
                assert!(a.contains("Stop. Do not repeat") && a.contains("independent"));
                assert!(!a.contains("again") && !a.contains("safe to unplug"));
            }
        }
    }

    /// Every real firmware image on disk: the manifest checks must accept it, and the part Windows marks critical must be
    /// exactly the boot part (stage 1) that XPadZap has never written, so the new rule changes nothing for known models.
    #[test]
    #[ignore = "requires firmware images in XPADZAP_FW_DIR"]
    fn the_critical_flag_is_the_boot_part_in_every_real_image() {
        let dir = std::env::var("XPADZAP_FW_DIR").expect("set XPADZAP_FW_DIR");
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".bin") { continue; }
            let data = std::fs::read(e.path()).unwrap();
            let img = image::parse(&data).unwrap_or_else(|er| panic!("{name}: {er}"));
            // (the Dura/Norl/Orre/Nico/Park images use another layout that XPadZap refuses anyway; one of them has a stage 1 that is NOT flagged)
            if image::layout_problems(&img, &name).is_empty() {
                for s in &img.stages { assert_eq!(s.critical(), s.stage == 1, "{name}: stage {}", s.stage); }
                if (img.vid, img.pid) == series::SERIES && (img.major, img.minor, img.build) != (5, 23, 6) {
                    assert!(plan(&data).is_err(), "unapproved Series release");
                    continue;
                }
                let p = plan(&data).unwrap();
                assert!(p.iter().all(|s| s.stage != 1), "{name}");
                assert_eq!(p.len(), img.stages.iter().filter(|s| !s.critical()).count(), "{name}");
            }
            n += 1;
        }
        assert!(n > 0, "no firmware files found in XPADZAP_FW_DIR");
    }
}

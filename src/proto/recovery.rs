//! Recognize the legacy 1914 pre-data stop, not a general trace format.
//! The only Link used here is a recording. Never replay captured bytes to USB.
use super::*;

#[cfg(all(target_os = "linux", feature = "legacy-1914"))]
mod prefix;
#[cfg(all(target_os = "linux", feature = "legacy-1914"))]
pub(crate) use prefix::{matches_prefix, replay_pair, replay_ten, MAIN_STOP, TEN_STOP};

#[cfg(any(test, all(target_os = "linux", feature = "legacy-1914")))]
mod ten;
#[cfg(all(target_os = "linux", feature = "legacy-1914"))]
pub(crate) use ten::read_ten;
#[cfg(any(test, all(target_os = "linux", feature = "legacy-1914", feature = "flash")))]
pub(super) mod tail;
#[cfg(all(target_os = "linux", feature = "legacy-1914", feature = "flash"))]
pub(crate) use tail::tail_committed;

pub(crate) const STOP: &str = "stage 3 changed since preflight outside the approved transition";

struct Recording<'a> { rows: std::collections::VecDeque<&'a str> }

impl Recording<'_> {
    fn note(&mut self, text: &str) -> Result<(), String> {
        if self.rows.pop_front().and_then(|r| r.strip_prefix("# ")) != Some(text) {
            return Err("unexpected trace note".into());
        }
        Ok(())
    }

    // Only status reports and device announcements may surround a power transition.
    fn idle(&mut self) -> Result<(), String> {
        while self.rows.front().is_some_and(|r| r.starts_with("< ")) {
            let packet = self.recv(Duration::ZERO)?.ok_or("missing status")?;
            if !matches!(packet.as_slice(), [3, 0x20, _, 4, _, _, _, _])
                && !matches!(packet.as_slice(), [2, 0x20, _, 28, ..] if packet.len() == 32) {
                return Err("unexpected traffic between sessions".into());
            }
        }
        Ok(())
    }
}

impl Link for Recording<'_> {
    fn send(&mut self, packet: &[u8]) -> Result<(), String> {
        if self.rows.pop_front().and_then(|r| r.strip_prefix("> ")) != Some(image::hex(packet).as_str()) {
            return Err("unexpected host request".into());
        }
        Ok(())
    }

    fn recv(&mut self, _: Duration) -> Result<Option<Vec<u8>>, String> {
        let text = self.rows.pop_front().and_then(|r| r.strip_prefix("< ")).ok_or("missing reply")?;
        if !text.bytes().all(|b| b.is_ascii_hexdigit()) || text.is_empty() || text.len() > 128 || text.len() % 2 != 0 {
            return Err("invalid frame".into());
        }
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i+2], 16)
            .map_err(|_| "invalid frame".into())).collect::<Result<Vec<_>, _>>().map(Some)
    }
}

// Match every host packet (including ACKs), both identity exchanges, every
// component query, and both BEGIN parameters against the pinned image. No
// block hash, DATA or COMMIT can be consumed by this script. Count packets
// as well: live waits tolerate some strays, but this classification must not.
fn replay(plan: &Plan<'_>, body: &str) -> Result<(), String> {
    series::approve(Some(series::SERIES), plan, &series::START)?;
    let mut tape = Recording { rows: Default::default() };
    let mut last = 0.0;
    for row in body.lines() {
        let (time, text) = row.trim_start().split_once(' ').ok_or("invalid row")?;
        let time = time.parse::<f64>().map_err(|_| "invalid timestamp")?;
        if !time.is_finite() || time < last { return Err("invalid trace order".into()); }
        last = time;
        tape.rows.push_back(text);
    }
    for n in 1..=2 {
        tape.note(&format!("connection {n} open"))?;
        tape.idle()?;
        let before = tape.rows.len();
        let mut s = Session::new(&mut tape);
        s.expected_id = Some(series::SERIES);
        s.power_on()?;
        s.led()?;
        s.info(Some(series::SERIES))?;
        let expected = if n == 1 { series::START } else { series::RESTARTED_FOUR };
        let scan = |s: &mut Session<'_, Recording<'_>>, order: [usize; 3]| -> Result<(), String> {
            for i in order {
                if s.query(plan[i].stage)? != expected[i] { return Err("unexpected version".into()); }
            }
            Ok(())
        };
        scan(&mut s, [0, 1, 2])?;
        if n == 1 {
            scan(&mut s, [1, 2, 0])?;
            if s.begin(&plan[0])? != 4 { return Err("main not busy".into()); }
            s.link.note("stage 2 is in use; rechecking all parts before stage 4")?;
            scan(&mut s, [0, 2, 1])?;
            if s.begin(&plan[1])? != 3 { return Err("missing stage 4 restart".into()); }
            s.reset()?;
            // Power + LED + 12 exchanges of four packets + note + reset.
            if before - s.link.rows.len() != 52 { return Err("unexpected first session length".into()); }
            s.link.idle()?;
        } else if before - s.link.rows.len() != 18 { return Err("unexpected second session length".into()); }
    }
    tape.note(&format!("FAULT inconsistent-stages state=untouched stage=Some(3) block=None status=None: {STOP}"))?;
    tape.note(&format!("STOPPED: {STOP}"))?;
    if !tape.rows.is_empty() { return Err("unexpected trailing traffic".into()); }
    Ok(())
}

pub(crate) fn legacy_snapshot(live: &[Version]) -> bool { live == series::RESTARTED_FOUR }

// A separate entry point for an externally bound, durably reserved legacy
// attempt. Neither a matching recording nor the version tuple is a permit.
#[cfg(any(test, all(target_os = "linux", feature = "legacy-1914", feature = "flash")))]
pub(super) fn legacy_update(plan: &Plan<'_>, live: &[Version]) -> Result<Update, String> {
    if !matches!(plan.release, series::Release::Merl5236) || !legacy_snapshot(live) {
        return Err(refuse_approval("requires the pinned MERL plan and exact post-restart component snapshot"));
    }
    // The immutable release fixes the layout including the shared pair. Start
    // with no commits and no permission for further unexplained version changes.
    Ok(Update { id: series::SERIES, snapshot: Snapshot::Checked(live.to_vec()), flashed: vec![false; 3],
        shared_three: Some(2), allow_zero_three: true, series_four_restart: false, require_four_prefix: 0, main_only: false,
        just_committed: None, last_bcd: None })
}

#[cfg(any(test, all(target_os = "linux", feature = "legacy-1914")))]
pub(crate) fn main_snapshot(live: &[Version]) -> bool { live == series::MAIN_PENDING }

#[cfg(any(test, all(target_os = "linux", feature = "legacy-1914", feature = "flash")))]
pub(super) fn main_update(plan: &Plan<'_>, live: &[Version]) -> Result<Update, String> {
    if !matches!(plan.release, series::Release::Merl5236) || !main_snapshot(live)
        || plan[0].stage != 2 || plan[0].addr != 0x1000_5000 || plan[0].data.len() != 0x22000
        || plan[0].data[0x21000..].iter().any(|&b| b != 0xff) {
        return Err(refuse_approval("requires the exact deferred main snapshot and MERL padding"));
    }
    Ok(Update { id: series::SERIES, snapshot: Snapshot::Checked(live.to_vec()), flashed: vec![false; 3],
        shared_three: None, allow_zero_three: false, series_four_restart: false, require_four_prefix: 0,
        main_only: true, just_committed: None, last_bcd: None })
}

#[cfg(all(target_os = "linux", feature = "legacy-1914", feature = "flash"))]
pub(crate) fn continue_once<L: Link>(permit: crate::api::legacy::Permit, open: impl UpdateConnections<L>,
    plan: &Plan<'_>, live: &[Version], on: &mut dyn FnMut(Event)) -> Result<Vec<Vec<Op>>, String> {
    use crate::api::legacy::Origin;
    let update = match permit.mode() {
        Origin::TenBlocks => return tail::finish(open, plan, live, on),
        Origin::MainOnly => main_update(plan, live)?,
        mode => {
            let mut u = legacy_update(plan, live)?;
            u.require_four_prefix = match mode { Origin::TwoBlocks => 2, Origin::FiveBlocks => 5, _ => 0 };
            u
        }
    };
    update_sessions(open, plan, update, on)
}

// Never expose arbitrary packet contents from protocol errors to CLI output.
pub(crate) fn matches_stop(plan: &Plan<'_>, body: &str) -> bool {
    body.len() <= 16_384 && body.ends_with('\n') && replay(plan, body).is_ok()
}

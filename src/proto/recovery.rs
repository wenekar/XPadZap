//! Recognize the legacy 1914 pre-data stop, not a general trace format.
//! The only Link used here is a recording. Never replay captured bytes to USB.
use super::*;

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

// Never expose arbitrary packet contents from protocol errors to CLI output.
pub(crate) fn matches_stop(plan: &Plan<'_>, body: &str) -> bool {
    body.len() <= 16_384 && body.ends_with('\n') && replay(plan, body).is_ok()
}

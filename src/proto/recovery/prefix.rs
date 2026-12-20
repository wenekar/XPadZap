//! Recognize the partial transfers and pair commits offline. No USB or file I/O.
use super::*;

struct Tape<'a> { input: Recording<'a>, reached_end: bool, last: u8 }
impl Link for Tape<'_> {
    fn send(&mut self, p: &[u8]) -> Result<(), String> {
        if self.input.rows.is_empty() {
            // The previous engine stopped BEFORE sending this ACK.
            self.reached_end = p == [1,0x20,self.last,9,0,0x0c,0x20,2,0,0,0,0,0];
            return Err("end of saved session".into());
        }
        self.input.send(p)
    }
    fn recv(&mut self, t: Duration) -> Result<Option<Vec<u8>>, String> {
        if self.input.rows.front().is_some_and(|r| r.starts_with("> ")) {
            if t > PAUSE_AFTER_STATUS { return Err("missing reply".into()); }
            return Ok(None);
        }
        self.input.recv(t)
    }
}

pub(crate) fn matches_prefix(plan: &Plan<'_>, body: &str, five: bool) -> bool {
    if !matches!(plan.release, series::Release::Merl5236) || !body.ends_with('\n') || body.len() > 49_152 { return false; }
    replay_prefix(plan, body, five).is_ok()
}

fn parse_rows(body: &str) -> Result<std::collections::VecDeque<&str>, String> {
    let mut rows = std::collections::VecDeque::new();
    let mut last = 0.0;
    for line in body.lines() {
        let (time, row) = line.trim_start().split_once(' ').ok_or("missing time")?;
        let time = time.parse::<f64>().map_err(|_| "bad time")?;
        if !time.is_finite() || time < last { return Err("time reversal".into()); }
        last = time;
        rows.push_back(row);
    }
    Ok(rows)
}

fn replay_prefix(plan: &Plan<'_>, body: &str, five: bool) -> Result<(), String> {
    let mut rows = parse_rows(body)?;
    let (count, addr, last) = if five { (325,"1002b000",27) } else { (229,"10028000",22) };
    if rows.len() != count + 4
        || rows.pop_back() != Some("# STOPPED: duplicate or out-of-order firmware reply")
        || rows.pop_back() != Some(format!("# FAULT bad-reply state=part-partially-written stage=Some(4) block=Some(\"{addr}\") status=None: duplicate or out-of-order firmware reply").as_str())
        || rows.back().copied() != Some(format!("< 0c30{last:02x}020400").as_str()) { return Err("different termination".into()); }
    let mut tape = Tape { input: Recording { rows }, reached_end: false, last };
    tape.input.note("connection 1 open")?;
    for n in 2..=4 {
        let status = tape.input.recv(Duration::ZERO)?.ok_or("missing status")?;
        if !matches!(status.as_slice(), [3,0x20,k,4,_,_,_,_] if *k == n) { return Err("bad status".into()); }
    }
    let mut s = Session::new(&mut tape);
    s.expected_id = Some(series::SERIES);
    s.ts = false;
    s.power_on()?;
    s.led()?;
    s.info(Some(series::SERIES))?;
    let scan = |s: &mut Session<'_, Tape<'_>>, order: [usize; 3]| -> Result<(),String> {
        for i in order {
            if s.query(plan[i].stage)? != series::RESTARTED_FOUR[i] { return Err("different preflight".into()); }
        }
        Ok(())
    };
    scan(&mut s, [0,1,2])?;
    scan(&mut s, [1,2,0])?;
    if s.begin(&plan[0])? != 4 { return Err("stage 2 not busy".into()); }
    s.link.input.note("stage 2 is in use; rechecking all parts before stage 4")?;
    scan(&mut s, [0,2,1])?;
    if s.begin(&plan[1])? != 0 { return Err("stage 4 not accepted".into()); }
    let previous = if five { 2 } else { 0 };
    let final_index = if five { 4 } else { 1 };
    for i in 0..final_index {
        let block = s.block(&plan[1], i, i < previous)?;
        if !matches!((block,i < previous),(Block::Written,false)|(Block::Skipped,true)) { return Err("different stored prefix".into()); }
    }
    s.verify_block_gaps = five;
    if s.block(&plan[1],final_index,false).is_ok() || !s.link.reached_end || s.pending_recheck != five {
        return Err("different terminal block".into());
    }
    Ok(())
}

pub(crate) const MAIN_STOP: &str = "USB firmware 5.23 contradicts stage 2 (5.9)";
pub(crate) const TEN_STOP: &str = "unexpected GIP status sequence";

// An offline recording, never the physical Link. Match each transfer against
// the pinned bytes and require the exact missing-hash boundary before DATA 11.
pub(crate) fn replay_ten(plan: &Plan<'_>, body: &str) -> Result<(),String> {
    series::approve(Some(series::SERIES), plan, &series::START)?;
    let rows = parse_rows(body)?;
    if !body.ends_with('\n') || rows.len() != 954 { return Err("different stage 2 trace size".into()); }
    let mut tape = Tape { input: Recording { rows }, reached_end: false, last: 0 };
    tape.input.note("connection 1 open")?;
    // One queued input report, then three heartbeats before power-on.
    let input = tape.input.recv(Duration::ZERO)?.ok_or("missing input report")?;
    if input.len() != 48 || !input.starts_with(&[32,0,3,44]) { return Err("different input framing".into()); }
    for seq in 3..=5 {
        if !matches!(tape.input.recv(Duration::ZERO)?.as_deref(),Some([3,32,k,4,_,_,_,_]) if *k == seq) {
            return Err("different initial heartbeat".into());
        }
    }
    let mut s = Session::new(&mut tape);
    s.expected_id = Some(series::SERIES);
    s.ts = false;
    s.power_on()?;
    s.led()?;
    let info = s.info_raw()?;
    check_info(&info,Some(series::SERIES))?;
    series::check_main_info(&info)?;
    series::check_other_partitions(&mut s)?;
    for i in [0,1,2,1,2,0] {
        if query_checked(&mut s,plan[i].stage,Some(false))? != series::MAIN_PENDING[i] {
            return Err("different deferred snapshot".into());
        }
    }
    if s.begin(&plan[0])? != 0 { return Err("stage 2 not accepted".into()); }
    s.verify_block_gaps = true;
    for i in 0..10 {
        let gaps = s.gap_count;
        if !matches!(s.block(&plan[0],i,false)?,Block::Written) { return Err("missing stage 2 data".into()); }
        if gaps != s.gap_count { s.link.input.note("confirmed block hash after a single missing sequence number")?; }
        s.wait_quiet(PAUSE_AFTER_STATUS,None,"unexpected stage 2 traffic")?;
    }
    if s.gap_count != 2 || s.device_seq != Some(46) || s.seq != 38 || s.pending_recheck {
        return Err("different stage 2 exchange".into());
    }
    // Match the last request and its transport ACK, not a successful HASH.
    s.link.send(&[12,48,38,9,3,0,0xf0,0,16,0,16,0,0])?;
    if s.link.recv(Duration::ZERO)?.as_deref() != Some(&[1,32,38,9,0,12,32,9,0,0,0,0,0])
        || !matches!(s.link.recv(Duration::ZERO)?.as_deref(),Some([3,32,48,4,_,_,_,_])) {
        return Err("different stage 2 stop".into());
    }
    tape.input.note(&format!("FAULT bad-reply state=part-partially-written stage=Some(2) block=Some(\"1000f000\") status=None: {TEN_STOP}"))?;
    tape.input.note(&format!("STOPPED: {TEN_STOP}"))?;
    if !tape.input.rows.is_empty() { return Err("unexpected trailing traffic".into()); }
    Ok(())
}

// Replay the full two commits, including every address, skipped hash, DATA byte,
// acknowledgment and confirmation query. The final connection is read-only.
pub(crate) fn replay_pair(plan: &Plan<'_>, body: &str) -> Result<(), String> {
    series::approve(Some(series::SERIES), plan, &series::START)?;
    let rows = parse_rows(body)?;
    if !body.ends_with('\n') || rows.len() != 19600 { return Err("different pair trace size".into()); }
    let mut tape = Tape { input: Recording { rows }, reached_end: false, last: 0 };
    for n in 1..=3 {
        tape.input.note(&format!("connection {n} open"))?;
        tape.input.idle()?;
        let mut s = Session::new(&mut tape);
        s.expected_id = Some(series::SERIES);
        s.ts = false;
        s.power_on()?;
        s.led()?;
        s.info(Some(series::SERIES))?;
        let mut expected = series::RESTARTED_FOUR;
        if n >= 2 { expected[1] = plan[1].ver; }
        if n == 3 { expected[2] = plan[2].ver; }
        let scan = |s: &mut Session<'_, Tape<'_>>, order: [usize; 3]| -> Result<(),String> {
            for i in order {
                let raw = s.query_raw(plan[i].stage)?;
                if parse_query_reply(&raw, plan[i].stage) != Some(expected[i]) { return Err("different pair versions".into()); }
                if n == 3 { series::check_partition(plan[i].stage, &raw, false)?; }
            }
            Ok(())
        };
        scan(&mut s,[0,1,2])?;
        if n == 3 { break; }
        if n == 1 {
            scan(&mut s,[1,2,0])?;
            if s.begin(&plan[0])? != 4 { return Err("no busy main".into()); }
            s.link.input.note("stage 2 is in use; rechecking all parts before stage 4")?;
            scan(&mut s,[0,2,1])?;
        } else { scan(&mut s,[0,1,2])?; }
        if s.begin(&plan[n])? != 0 { return Err("missing component acceptance".into()); }
        s.verify_block_gaps = true;
        let mut writes = 0;
        for i in 0..126 {
            let gaps = s.gap_count;
            match s.block(&plan[n], i, n == 1 && i < 5)? {
                Block::Written => writes += 1,
                Block::Skipped => (),
                Block::NotInProgress => return Err("lost component".into()),
            }
            if s.gap_count != gaps { s.link.input.note("confirmed block hash after a single missing sequence number")?; }
            s.wait_quiet(PAUSE_BEFORE_REQUEST, None, "unexpected recorded block traffic")?;
        }
        if (writes,s.gap_count) != if n == 1 { (111,6) } else { (108,4) } || !s.commit()? {
            return Err("missing acknowledged pair commit".into());
        }
        s.reset()?;
        s.link.input.idle()?;
    }
    tape.input.note(&format!("FAULT inconsistent-stages state=earlier-parts-done stage=Some(2) block=None status=None: {MAIN_STOP}"))?;
    tape.input.note(&format!("STOPPED: {MAIN_STOP}"))?;
    if !tape.input.rows.is_empty() { return Err("unexpected trailing transfer".into()); }
    Ok(())
}

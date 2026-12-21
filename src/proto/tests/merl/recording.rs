//! Reconstruct the historical pre-DATA stop with a simulator only. Its busy
//! BEGIN(2) and subsequent BEGIN(4) are not the fresh install sequence.
use super::*;
use std::fmt::Write;

struct Recorded<'a> { inner: Fake, body: &'a mut String }

impl Link for Recorded<'_> {
    fn send(&mut self, packet: &[u8]) -> Result<(), String> {
        writeln!(self.body, "0 > {}", image::hex(packet)).unwrap();
        self.inner.send(packet)
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        let packet = self.inner.recv(timeout)?;
        if let Some(p) = &packet { writeln!(self.body, "0 < {}", image::hex(p)).unwrap(); }
        Ok(packet)
    }
}

fn pre_data_stop(plan: &Plan<'_>) -> String {
    let pad = Pad::new(plan);
    let mut body = String::new();
    for n in 1..=2 {
        writeln!(body, "0 # connection {n} open").unwrap();
        let mut inner = Fake::open(&pad.dev);
        inner.out.clear(); // omit optional announcement so every row is required
        let mut wire = Recorded { inner, body: &mut body };
        let mut s = Session::new(&mut wire);
        s.expected_id = ID;
        s.power_on().unwrap();
        s.led().unwrap();
        s.info(ID).unwrap();
        for stage in [2, 4, 3] { s.query(stage).unwrap(); }
        if n == 1 {
            for stage in [4, 3, 2] { s.query(stage).unwrap(); }
            pad.dev.borrow_mut().k.begin = 4;
            assert_eq!(s.begin(&plan[0]).unwrap(), 4);
            writeln!(s.link.body, "0 # stage 2 is in use; rechecking all parts before stage 4").unwrap();
            for stage in [2, 3, 4] { s.query(stage).unwrap(); }
            pad.dev.borrow_mut().k.begin = 3;
            assert_eq!(s.begin(&plan[1]).unwrap(), 3);
            s.reset().unwrap();
            pad.dev.borrow_mut().ver.insert(3, ZERO);
        }
    }
    assert_eq!(pad.dev.borrow().written, 0);
    let reason = recovery::STOP;
    writeln!(body, "0 # FAULT inconsistent-stages state=untouched stage=Some(3) block=None status=None: {reason}").unwrap();
    writeln!(body, "0 # STOPPED: {reason}").unwrap();
    body
}

#[test]
fn recording_requires_both_complete_sessions_and_no_extra_commands() {
    let _g = guard();
    let plan = fixtures();
    let text = pre_data_stop(&plan);
    assert!(recovery::matches_stop(&plan, &text));
    for row in text.lines() {
        let missing = text.replacen(&format!("{row}\n"), "", 1);
        assert!(!recovery::matches_stop(&plan, &missing));
    }
    for bad in [
        text.replace("connection 2", "connection 3"),
        text.replace(" > ", " < "),
        text.replace("# STOPPED", "> 0c30000105\n0 # STOPPED"),
        text.replace("< 0c30", "< zz30"),
        text.replace("0 # connection 2", "1 # connection 2"), // timestamps would regress
        format!("{text}1 > 0c30000105\n"),
    ] {
        assert!(!recovery::matches_stop(&plan, &bad));
    }
    assert!(series::approve(ID, &plan, &series::RESTARTED_FOUR).is_err());
}

#[test]
#[ignore = "requires the private Microsoft MERL 5.23.6 image"]
fn rehearsal_plan_recognizes_the_record_but_never_approves_the_stopped_snapshot() {
    let _g = guard();
    let dir = std::env::var_os("XPADZAP_FW_DIR").expect("set XPADZAP_FW_DIR");
    let name = crate::known::model_for_pid(0x0b12).unwrap().fws.iter()
        .find(|f| (f.major, f.minor, f.build) == NEW).unwrap().file;
    let data = std::fs::read(std::path::Path::new(&dir).join(name)).unwrap();
    let body = pre_data_stop(&plan(&data).unwrap());
    let plan = crate::api::recovery::rehearsal_plan(name, &data, &body);
    assert!(series::approve(ID, &plan, &series::RESTARTED_FOUR).is_err());
}

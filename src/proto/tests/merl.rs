//! Model the *observable* MERL protocol, not the controller's internal banks.
//! Both 4 and 3 really use 0x10027000. Inspect the received range at each
//! commit before the next component can overwrite it. No USB access.
use super::*;
use std::{cell::RefCell, rc::Rc};

mod gaps;
mod gui;
mod partitions;
mod recording;

const ID: Option<(u16, u16)> = Some((0x045e, 0x0b12));
const OLD: (u16, u16, u32) = (5, 9, 2709);
const NEW: (u16, u16, u32) = (5, 23, 6);
const NEW_4: (u16, u16, u32) = (5, 23, 330);
const ZERO: (u16, u16, u32) = (0, 0, 0);
const OLD_4: (u16, u16, u32) = (5, 9, 328);
const START: [(u16, u16, u32); 3] = [OLD, OLD_4, OLD];
const FINISH: [(u16, u16, u32); 3] = [NEW, NEW_4, NEW];

// Test-only substitute for the private image. Real digest checks run below.
pub(in crate::proto) fn fixtures() -> Plan<'static> {
    static MAIN: [u8; 0x22000] = {
        let mut bytes = [2; 0x22000];
        let mut i = 0x21000;
        while i < bytes.len() { bytes[i] = 0xff; i += 1; }
        bytes
    };
    static FOUR: [u8; 0x7e000] = [4; 0x7e000];
    static THREE: [u8; 0x7e000] = [3; 0x7e000];
    Plan { release: series::Release::Merl5236, stages: vec![
        PlanStage { stage: 2, addr: 0x1000_5000, len: 0x22000, ver: NEW, data: &MAIN },
        PlanStage { stage: 4, addr: 0x1002_7000, len: 0x7e000, ver: NEW_4, data: &FOUR },
        PlanStage { stage: 3, addr: 0x1002_7000, len: 0x7e000, ver: NEW, data: &THREE },
    ] }
}

#[derive(Default)]
struct Scenario {
    duplicate_four: bool,
    old_reply: Option<Vec<u8>>,
    busy: Option<u32>,
    restart_four: bool,
    zero_on_four_restart: bool,
    restart_three: u32,
    restart_main: bool,
    lose_four_after_three: bool,
    lose_commit_ack: Option<u32>,
    interrupt: Option<(u32, bool)>, // false: torn programming, true: stored but no ACK
    damage_block: Option<u32>,
    fail_reset: Option<u32>,
    fail_query_after_four: Option<u8>,
    lose_sixth_hash: Option<u32>,
    change_after_query: Option<(u32, u32)>, // query ordinal, component to change
    queries: u32,
    commits: Vec<u32>,
    attempts: Vec<u32>,
}

struct Pad<'a> {
    stages: &'a Plan<'a>,
    dev: Rc<RefCell<Dev>>,
    scenario: RefCell<Scenario>,
}

impl<'a> Pad<'a> {
    fn new(stages: &'a Plan<'a>) -> Self {
        let dev = fake_dev(stages, OLD, Knobs::ok());
        dev.borrow_mut().id = ID.unwrap();
        dev.borrow_mut().ver.extend([(4, OLD_4), (1, OLD), (5, ZERO), (6, ZERO), (7, ZERO)]);
        Self { stages, dev, scenario: RefCell::default() }
    }

    fn open(&self) -> Wire<'_> {
        // Change capabilities after the application install, independently
        // of injected component report faults or USB descriptor overrides.
        let bcd = if self.scenario.borrow().commits.contains(&3) { 0x0517 } else { 0x0509 };
        Wire { pad: self, link: Fake::open(&self.dev), bcd: Some(bcd), layout: bcd == 0x0517 }
    }

    fn update(&self) -> Result<Vec<Vec<Op>>, String> {
        run_update_approved(|_| Ok(self.open()), self.stages, ID, &START, &mut |_| {})
    }

    fn check_complete(&self) {
        let d = self.dev.borrow();
        assert!(self.stages.iter().all(|s| d.ver[&s.stage] == s.ver));
        assert_eq!(self.scenario.borrow().commits, [4, 3, 2]);
        assert!(last_fault().is_none());
    }
}

struct Wire<'a> {
    pad: &'a Pad<'a>,
    link: Fake,
    bcd: Option<u16>,
    layout: bool,
}

impl Link for Wire<'_> {
    fn usb_bcd(&self) -> Option<u16> { self.bcd }

    fn send(&mut self, p: &[u8]) -> Result<(), String> {
        let mut sc = self.pad.scenario.borrow_mut();
        let cmd = (p[0] == 0x0c && p[1] == 0x30).then(|| p[4]);
        if p[0] == 5 && p[4] == 7 && sc.fail_reset == Some(self.pad.dev.borrow().resets + 1) {
            return Err("simulated reset send failure".into());
        }
        if cmd == Some(1) && sc.commits == [4] && sc.fail_query_after_four == Some(p[5]) {
            return Err("query after stage 4 failed".into());
        }
        if cmd == Some(2) {
            let stage = u32::from_le_bytes(p[5..9].try_into().unwrap());
            let st = self.pad.stages.iter().find(|s| s.stage == stage).unwrap();
            assert_eq!((p.len(), p[3]), (25, 21));
            assert_eq!(p[9..13], st.addr.to_le_bytes());
            assert_eq!(p[13..17], st.len.to_le_bytes());
            sc.attempts.push(stage);
            let mut d = self.pad.dev.borrow_mut();
            // A willing device is not permission to start the growing main image.
            if stage == 2 {
                assert_eq!(sc.commits, [4, 3]);
                assert_eq!([d.ver[&2], d.ver[&4], d.ver[&3]], [OLD, NEW_4, NEW]);
            }
            d.k.begin = if sc.busy == Some(stage) {
                4
            } else if stage == 4 && sc.restart_four {
                sc.restart_four = false;
                // PR #1's first trace: no block or commit before the next scan.
                if sc.zero_on_four_restart { d.ver.insert(3, ZERO); }
                3
            } else if stage == 2 && sc.restart_main && sc.commits == [4, 3] {
                sc.restart_main = false;
                3
            } else if stage == 3 && sc.restart_three > 0 {
                sc.restart_three -= 1;
                3
            } else { 0 };
        }
        if cmd == Some(3) {
            let id = self.pad.dev.borrow().pending.unwrap().0;
            let st = self.pad.stages.iter().find(|s| s.stage == id).unwrap();
            let addr = u32::from_le_bytes(p[5..9].try_into().unwrap());
            assert_eq!(p[9..13], 4096u32.to_le_bytes());
            assert!(addr % 4096 == 0 && (st.addr..st.addr + st.len).contains(&addr));
            if sc.lose_sixth_hash == Some(id) && addr == st.addr + 5 * 4096 {
                sc.lose_sixth_hash = None;
                return Err("simulated loss at sixth hash".into());
            }
        }
        if cmd == Some(5) {
            let d = self.pad.dev.borrow();
            let (id, ver) = d.pending.unwrap();
            let st = self.pad.stages.iter().find(|s| s.stage == id).unwrap();
            assert_eq!(ver, st.ver);
            for (i, bytes) in st.data.chunks_exact(4096).enumerate() {
                let addr = st.addr + i as u32 * 4096;
                let held = d.memory.get(&addr).map(Vec::as_slice).unwrap_or(&[0xff; 4096]);
                assert!(held == bytes, "wrong received bytes at {id}:{addr:x}");
            }
            sc.commits.push(id);
        }
        let before = self.pad.dev.borrow().written;
        if sc.interrupt == Some((before + 1, false)) && p[0] == 0x0c && p[1] == gip::FLAG_MID && self.link.payload.len() >= 2048 {
            sc.interrupt = None;
            // Model a torn block: the received prefix reaches flash but the
            // suffix still contains old bytes, possibly from the shared range.
            let mut d = self.pad.dev.borrow_mut();
            let prefix = &self.link.payload[8..];
            assert!(prefix.len() < 4096);
            let block = d.memory.entry(self.link.last_addr).or_insert_with(|| vec![0xff; 4096]);
            block[..prefix.len()].copy_from_slice(prefix);
            return Err("simulated disconnect mid-transfer".into());
        }
        self.link.send(p)?;
        let mut d = self.pad.dev.borrow_mut();
        if cmd == Some(1) {
            sc.queries += 1;
            if sc.duplicate_four && sc.queries == 2 {
                sc.old_reply = self.link.out.back().cloned();
            }
            if sc.duplicate_four && sc.queries == 6 {
                // After the new request ACK but before the real version reply.
                self.link.out.insert(1, sc.old_reply.take().unwrap());
            }
            if let Some((at, stage)) = sc.change_after_query {
                if at == sc.queries { d.ver.insert(stage, (5, 24, 0)); }
            }
        }
        if d.written != before {
            if sc.damage_block == Some(d.written) {
                d.memory.get_mut(&self.link.last_addr).unwrap()[123] ^= 1;
            }
            // An interrupted application component may report 0.0.0. Model
            // the main stage as reporting the last committed version.
            if d.pending.unwrap().0 == 3 { d.ver.insert(3, ZERO); }
            if sc.interrupt == Some((d.written, true)) {
                sc.interrupt = None;
                return Err("simulated disconnect before block ACK".into());
            }
        }
        if cmd == Some(5) && d.k.commit == [5, 3] {
            match sc.commits.last() {
                Some(4) => { d.ver.insert(3, ZERO); }
                Some(3) if sc.lose_four_after_three => { d.ver.insert(4, ZERO); }
                _ => {}
            }
            if sc.lose_commit_ack == sc.commits.last().copied() {
                sc.lose_commit_ack = None;
                return Err("simulated disconnect after commit".into());
            }
        }
        Ok(())
    }

    fn recv(&mut self, t: Duration) -> Result<Option<Vec<u8>>, String> {
        let Some(mut p) = self.link.recv(t)? else { return Ok(None); };
        // 5.9 has no layout extension, even after committing 4.
        if self.layout && p.starts_with(&[12, 48]) && p[4] == 1 { partitions::extend_reply(&mut p); }
        Ok(Some(p))
    }
}

#[test]
fn restart_four_and_all_versions_and_partitions_are_read_back_together() {
    let _g = guard();
    let stages = fixtures();
    let pad = Pad::new(&stages);
    pad.scenario.borrow_mut().restart_four = true;
    let sessions = pad.update().unwrap();
    assert_eq!(pad.scenario.borrow().attempts, [4, 4, 3, 2]);
    assert_eq!(sessions.last().unwrap(), &[Op::Info, Op::Query(1), Op::Query(5), Op::Query(6), Op::Query(7), Op::Query(2), Op::Query(4), Op::Query(3), Op::Reset(7)]);
    pad.check_complete();
}

#[test]
fn restart_four_can_expose_zero_three_before_any_data() {
    let _g = guard();
    let stages = fixtures();
    let pad = Pad::new(&stages);
    pad.scenario.borrow_mut().restart_four = true;
    pad.scenario.borrow_mut().zero_on_four_restart = true;
    let sessions = run_update_approved(|n| {
        if n == 1 {
            let d = pad.dev.borrow();
            assert_eq!([d.ver[&2], d.ver[&4], d.ver[&3]], [OLD, OLD_4, ZERO]);
            assert_eq!(d.written, 0);
            assert!(pad.scenario.borrow().commits.is_empty());
        }
        Ok(pad.open())
    }, &stages, ID, &START, &mut |_| {}).unwrap();
    assert_eq!(pad.scenario.borrow().attempts, [4, 4, 3, 2]);
    assert_eq!(sessions.last().unwrap(), &[Op::Info, Op::Query(1), Op::Query(5), Op::Query(6), Op::Query(7), Op::Query(2), Op::Query(4), Op::Query(3), Op::Reset(7)]);
    pad.check_complete();
}

#[test]
fn zero_three_after_four_restart_requires_stable_readback() {
    let _g = guard();
    let stages = fixtures();
    for cause in ["changed-two", "changed-three", "lost-return", "busy-four", "wrong-bcd"] {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().restart_four = true;
        pad.scenario.borrow_mut().zero_on_four_restart = true;
        let result = run_update_approved(|n| {
            let mut wire = pad.open();
            if n == 1 {
                let mut sc = pad.scenario.borrow_mut();
                match cause {
                    "changed-two" => sc.change_after_query = Some((sc.queries + 3, 2)),
                    "changed-three" => sc.change_after_query = Some((sc.queries + 3, 3)),
                    "lost-return" => return Err("lost after BEGIN 4".into()),
                    "busy-four" => sc.busy = Some(4),
                    "wrong-bcd" => wire.bcd = Some(0x0517),
                    _ => unreachable!(),
                }
            }
            Ok(wire)
        }, &stages, ID, &START, &mut |_| {});
        assert!(result.is_err(), "{cause}");
        let f = last_fault().unwrap();
        assert_eq!(f.state, State::StageBegun, "{cause}");
        let attempts: &[u32] = match cause {
            "busy-four" => &[4, 4], _ => &[4],
        };
        assert_eq!(pad.scenario.borrow().attempts, attempts, "{cause}");
        assert_eq!(pad.dev.borrow().written, 0);
        assert!(pad.scenario.borrow().commits.is_empty());
    }
}

#[test]
fn fresh_zero_three_never_reaches_a_begin_even_when_four_would_restart() {
    let _g = guard();
    let stages = fixtures();
    let pad = Pad::new(&stages);
    pad.dev.borrow_mut().ver.insert(3, ZERO);
    pad.scenario.borrow_mut().restart_four = true;
    assert!(pad.update().is_err());
    let f = last_fault().unwrap();
    assert_eq!((f.code, f.stage), ("inconsistent-stages", Some(3)));
    assert!(pad.scenario.borrow().attempts.is_empty());
    assert_eq!(pad.dev.borrow().resets, 0);
}

#[test]
fn usb_must_report_523_after_both_shared_commits_including_restart_only_main() {
    let _g = guard();
    let stages = fixtures();
    for restart in [false, true] {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().restart_main = restart;
        pad.update().unwrap();
        pad.check_complete();
        let expected = if restart { vec![4, 3, 2, 2] } else { vec![4, 3, 2] };
        assert_eq!(pad.scenario.borrow().attempts, expected);
    }
    // A later process seeing the same tuple has no authority to finish it.
    assert!(series::approve(ID, &stages, &[OLD, NEW_4, NEW]).is_err());
}

#[test]
fn usb_descriptor_cannot_jump_early_revert_or_change_on_restart_only() {
    let _g = guard();
    let stages = fixtures();
    for (descriptors, attempts) in [
        (vec![0x0517], vec![]),
        (vec![0x0509, 0x0517], vec![4]),
        (vec![0x0509, 0x0509, 0x0517, 0x0509], vec![4, 3, 2]),
        (vec![0x0509, 0x0509, 0x0509], vec![4, 3]),
    ] {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().restart_main = true;
        let r = run_update_approved(|n| {
            let mut wire = pad.open();
            wire.bcd = Some(descriptors[n]);
            Ok(wire)
        }, &stages, ID, &START, &mut |_| {});
        assert!(r.unwrap_err().contains("USB firmware"));
        assert_eq!(pad.scenario.borrow().attempts, attempts);
        assert_eq!(pad.dev.borrow().ver[&2], OLD);
    }
}

#[test]
fn every_series_session_requires_a_known_usb_descriptor() {
    let _g = guard();
    let stages = fixtures();
    for (restart_only, at, attempts) in [
        (false, 0, vec![]), (true, 1, vec![4]), (false, 1, vec![4]),
        (false, 2, vec![4, 3]), (false, 3, vec![4, 3, 2]),
    ] {
        for bcd in [None, Some(0x0518)] {
            let pad = Pad::new(&stages);
            pad.scenario.borrow_mut().restart_four = restart_only;
            let r = run_update_approved(|n| {
                let mut wire = pad.open();
                if n == at { wire.bcd = bcd; }
                Ok(wire)
            }, &stages, ID, &START, &mut |_| {});
            assert!(r.unwrap_err().contains("USB firmware"));
            let f = last_fault().unwrap();
            assert_eq!((f.code, f.stage), ("inconsistent-stages", Some(2)));
            assert_eq!(f.state == State::Untouched, at == 0);
            if restart_only { assert_eq!(f.state, State::StageBegun); }
            assert_eq!(pad.scenario.borrow().attempts, attempts);
            assert_eq!(pad.dev.borrow().resets as usize, at);
        }
    }
}

#[test]
fn fault_stage_is_independent_of_an_acknowledged_but_unverified_commit() {
    let _g = guard();
    let stages = fixtures();
    for stage in [2, 4, 3] {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().fail_query_after_four = Some(stage);
        let error = pad.update().unwrap_err();
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.stage, f.block_addr), ("link-error", Some(stage as u32), None));
        assert_eq!(f.detail, error);
        assert!(error.contains("query after stage 4 failed"));
        // Stage 4 has only been read back when we get as far as querying 3.
        assert_eq!(f.state, if stage == 3 { State::EarlierStagesDone } else { State::StageCommitted });
        if stage == 2 { assert!(error.contains("stage 4 commit acknowledged but not yet verified")); }
        assert_eq!(pad.scenario.borrow().commits, [4]);
        assert_eq!(pad.dev.borrow().resets, 1);
    }
}

#[test]
fn stop_between_identity_and_claim_is_deferred_only_through_the_shared_pair() {
    struct Connections<'a> { pad: &'a Pad<'a>, stop: &'a StopRequest, at: usize }
    impl<'a> UpdateConnections<Wire<'a>> for Connections<'a> {
        fn open(&mut self, n: usize, defer_stop: bool) -> Result<Wire<'a>, String> {
            let pad = self.pad;
            if n == self.at { self.stop.request(); }
            crate::link::claim_if_running(defer_stop, || Ok(pad.open()))
        }
        fn wait_input(&mut self) -> Result<(), String> { panic!("no diagnostic cleanup after BEGIN") }
    }

    let _g = guard();
    let stages = fixtures();
    for at in [1, 2, 3] {
        let stop = StopRequest;
        let pad = Pad::new(&stages);
        let connections = Connections { pad: &pad, stop: &stop, at };
        let mut checked_three = false;
        let result = run_update_approved(connections, &stages, ID, &START, &mut |event| {
            if matches!(event, Event::Matched(3)) { checked_three = true; }
        });
        assert!(result.is_err() && stop_requested());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.state), ("stopped", State::StageCommitted));
        if at == 3 {
            assert_eq!(f.detail, STOP_BEFORE_CLAIM);
            assert_eq!(pad.scenario.borrow().attempts, [4, 3, 2]);
            assert_eq!(pad.dev.borrow().resets, 3);
        } else {
            assert!(checked_three);
            assert_eq!(pad.scenario.borrow().attempts, [4, 3]);
            assert_eq!(pad.scenario.borrow().commits, [4, 3]);
            assert_eq!(pad.dev.borrow().resets, 2);
        }
    }
}

#[test]
fn stop_at_four_restart_checks_the_return_and_finishes_only_a_disrupted_pair() {
    struct Restart<'a> { pad: &'a Pad<'a>, stop: &'a StopRequest, at: &'static str }
    struct Interrupt<'a> { wire: Wire<'a>, stop: &'a StopRequest, at: &'static str, session: usize }
    impl Link for Interrupt<'_> {
        fn usb_bcd(&self) -> Option<u16> { self.wire.usb_bcd() }
        fn recv(&mut self, t: Duration) -> Result<Option<Vec<u8>>, String> { self.wire.recv(t) }
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            self.wire.send(p)?;
            if (self.at == "reset" && self.session == 0 && p[0] == 5 && p[4] == 7)
                || (self.at == "second reset" && self.session == 1 && p[0] == 5 && p[4] == 7)
                || (self.at == "scan" && self.session == 1 && p.starts_with(&[12, 48]) && p[4] == 1 && p[5] == 2) {
                self.stop.request();
            }
            Ok(())
        }
    }
    impl<'a> UpdateConnections<Interrupt<'a>> for Restart<'a> {
        fn open(&mut self, n: usize, defer_stop: bool) -> Result<Interrupt<'a>, String> {
            if self.at == "claim" && n == 1 { self.stop.request(); }
            if self.at == "second reset" && n == 1 { self.pad.scenario.borrow_mut().restart_four = true; }
            crate::link::claim_if_running(defer_stop, || Ok(Interrupt {
                wire: self.pad.open(), stop: self.stop, at: self.at, session: n,
            }))
        }
        fn wait_input(&mut self) -> Result<(), String> { panic!("no reset after BEGIN") }
    }
    let _g = guard();
    let stages = fixtures();
    for at in ["reset", "claim", "scan", "second reset"] {
        for outcome in ["zero", "unchanged", "contradiction"] {
            if at == "second reset" && outcome != "zero" { continue; }
            let stop = StopRequest;
            let pad = Pad::new(&stages);
            pad.scenario.borrow_mut().restart_four = true;
            pad.scenario.borrow_mut().zero_on_four_restart = outcome != "unchanged";
            if outcome == "contradiction" { pad.scenario.borrow_mut().change_after_query = Some((6, 4)); }
            let connections = Restart { pad: &pad, stop: &stop, at };
            let mut checked_three = false;
            let result = run_update_approved(connections, &stages, ID, &START, &mut |event| {
                if matches!(event, Event::Matched(3)) { checked_three = true; }
            });
            assert!(result.is_err() && stop_requested());
            let fault = last_fault().unwrap();
            let sc = pad.scenario.borrow();
            if outcome == "zero" {
                assert!(checked_three, "stop at {at} stranded the shared pair");
                let expected: &[u32] = if at == "second reset" { &[4, 4, 4, 3] } else { &[4, 4, 3] };
                assert_eq!(sc.attempts, expected);
                assert_eq!(sc.commits, [4, 3]);
                assert_eq!((fault.code, fault.state), ("stopped", State::StageCommitted));
            } else {
                assert_eq!(sc.attempts, [4]);
                assert_eq!(pad.dev.borrow().written, 0);
                assert_eq!(fault.state, State::StageBegun);
                if outcome == "unchanged" {
                    assert_eq!(sc.queries, 9, "must recheck 2, 4 and 3 even after stop");
                    assert_eq!(fault.code, "stopped");
                } else {
                    assert_eq!((fault.code, fault.stage), ("inconsistent-stages", Some(4)));
                }
            }
        }
    }
}

#[test]
fn restart_loop_names_three_without_losing_the_risk_from_four() {
    let _g = guard();
    let stages = fixtures();
    let pad = Pad::new(&stages);
    pad.scenario.borrow_mut().restart_three = 4;
    assert!(pad.update().is_err());
    let f = last_fault().unwrap();
    assert_eq!((f.code, f.stage, f.status, f.state), ("restart-loop", Some(3), Some(3), State::EarlierStagesDone));
    assert_eq!(pad.scenario.borrow().commits, [4]);
    assert_eq!(pad.scenario.borrow().attempts, [4, 3, 3, 3, 3]);
}

#[test]
fn stop_pending_before_begin_four_never_starts_the_shared_pair() {
    let _g = guard();
    let stop = StopRequest;
    let stages = fixtures();
    let pad = Pad::new(&stages);
    struct FirstRead<'a>(&'a Pad<'a>);
    impl<'a> UpdateConnections<Wire<'a>> for FirstRead<'a> {
        fn open(&mut self, n: usize, _: bool) -> Result<Wire<'a>, String> {
            assert_eq!(n, 0);
            Ok(self.0.open())
        }
        fn wait_input(&mut self) -> Result<(), String> { Ok(()) }
    }
    let r = run_update_approved(FirstRead(&pad), &stages, ID, &START, &mut |event| {
        if matches!(event, Event::Info(text) if text.starts_with("stage 4 ->")) { stop.request(); }
    });
    assert!(r.is_err());
    let f = last_fault().unwrap();
    assert_eq!((f.code, f.stage, f.state), ("stopped", Some(4), State::Untouched));
    assert!(f.detail.contains("input returned"));
    assert!(pad.scenario.borrow().attempts.is_empty());
    assert_eq!(pad.dev.borrow().written, 0);
    assert_eq!(pad.dev.borrow().resets, 1, "read-only handback before any BEGIN");
}

#[test]
fn graceful_stop_during_a_shared_stage_checks_three_before_stopping_and_never_starts_two() {
    let _g = guard();
    let stages = fixtures();
    for during in [4, 3] {
        let stop = StopRequest;
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().restart_three = 1;
        let mut checked_three = false;
        let r = run_update_approved(|_| Ok(pad.open()), &stages, ID, &START, &mut |event| match event {
            Event::Block { stage, done: 1, .. } if stage == during => stop.request(),
            Event::Matched(3) => checked_three = true,
            _ => {}
        });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.stage, f.state), ("stopped", Some(3), State::StageCommitted));
        assert!(checked_three && stop_requested());
        assert_eq!(pad.scenario.borrow().attempts, [4, 3, 3]);
        let d = pad.dev.borrow();
        assert_eq!((d.ver[&4], d.ver[&3]), (NEW_4, NEW));
        assert_eq!(d.ver[&2], OLD);
    }
}

#[test]
fn stop_during_four_does_not_mask_a_fault_before_during_or_after_three() {
    let _g = guard();
    let stages = fixtures();
    for cause in ["busy", "commit", "snapshot", "descriptor"] {
        let stop = StopRequest;
        let pad = Pad::new(&stages);
        match cause {
            "busy" => pad.scenario.borrow_mut().busy = Some(3),
            "commit" => pad.scenario.borrow_mut().lose_commit_ack = Some(3),
            "snapshot" => pad.scenario.borrow_mut().lose_four_after_three = true,
            _ => {}
        }
        let r = run_update_approved(|n| {
            let mut wire = pad.open();
            if cause == "descriptor" && n == 1 { wire.bcd = None; }
            Ok(wire)
        }, &stages, ID, &START, &mut |event| {
            if matches!(event, Event::Block { stage: 4, done: 1, .. }) { stop.request(); }
        });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!(f.code, match cause {
            "busy" => "component-in-use", "commit" => "link-error", "snapshot" => "not-kept", _ => "inconsistent-stages",
        });
        assert_ne!(f.state, State::Untouched);
        assert_eq!(pad.scenario.borrow().attempts, if cause == "descriptor" { vec![4] } else { vec![4, 3] });
    }
}

#[test]
fn every_stage_is_fully_rehashed_between_last_data_and_commit_including_skipped_pages() {
    let _g = guard();
    let stages = fixtures();
    let pad = Pad::new(&stages);
    // The first application starts with one matching page; 3 must still
    // hash the shared address again. Main's final padding page also matches.
    pad.dev.borrow_mut().memory.insert(stages[1].addr, vec![4; 4096]);
    let logs = pad.update().unwrap();
    assert_eq!(pad.scenario.borrow().attempts, [4, 3, 2]);
    for (log, index) in logs.iter().zip([1, 2, 0]) {
        let part = &stages[index];
        let count = part.len as usize / 4096;
        let pages: Vec<_> = (0..count).map(|i| Op::BlockBegin(part.addr + i as u32 * 4096)).collect();
        let hashes: Vec<_> = log.iter().filter(|op| matches!(op, Op::BlockBegin(_))).collect();
        assert!(hashes.into_iter().eq(pages.iter().chain(&pages)));
        assert!(log.ends_with(&[Op::Commit, Op::Reset(7)]));
        assert_eq!(&log[log.len() - 2 - count..log.len() - 2], pages);
        let writes = log.iter().filter(|op| matches!(op, Op::Data { .. })).count();
        assert_eq!(writes, count - usize::from(part.stage != 3));
    }
    pad.check_complete();
}

#[test]
fn lost_sixth_hash_in_either_application_or_main_never_retries_or_commits_it() {
    let _g = guard();
    let stages = fixtures();
    for (i, stage) in [4, 3, 2].into_iter().enumerate() {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().lose_sixth_hash = Some(stage);
        assert!(pad.update().unwrap_err().contains("sixth hash"));
        let f = last_fault().unwrap();
        assert_eq!((f.state, f.stage), (State::StagePartial, Some(stage)));
        assert_eq!(pad.scenario.borrow().attempts, [4, 3, 2][..=i]);
        assert_eq!(pad.scenario.borrow().commits, [4, 3, 2][..i]);
        assert_eq!(pad.dev.borrow().resets as usize, i);
    }
}

#[test]
fn late_duplicate_cannot_authorize_begin_four() {
    let _g = guard();
    let stages = fixtures();
    let pad = Pad::new(&stages);
    pad.scenario.borrow_mut().duplicate_four = true;
    pad.scenario.borrow_mut().change_after_query = Some((5, 4));
    assert!(pad.update().unwrap_err().contains("duplicate"));
    assert!(pad.scenario.borrow().attempts.is_empty());
    assert_eq!(pad.dev.borrow().written, 0);
}

#[test]
fn first_hash_failure_after_an_earlier_commit_reports_the_new_begin() {
    let _g = guard();
    let stages = fixtures();
    let pad = Pad::new(&stages);
    let r = run_update_approved(|n| {
        if n == 1 { pad.dev.borrow_mut().k.hash = Some(9); }
        Ok(pad.open())
    }, &stages, ID, &START, &mut |_| {});
    assert!(r.is_err());
    let f = last_fault().unwrap();
    assert_eq!((f.stage, f.state), (Some(3), State::StageBegun));
    assert_eq!(pad.scenario.borrow().commits, [4]);
}

#[test]
fn manifest_order_is_preserved_but_not_the_install_order_and_current_is_a_no_op() {
    let _g = guard();
    let stages = fixtures();
    let pad = Pad::new(&stages);
    pad.update().unwrap();
    assert_eq!(pad.scenario.borrow().commits, [4, 3, 2]);
    assert!(stages.iter().map(|s| s.stage).eq([2, 4, 3]));
    let logs = run_update_approved(|_| Ok(pad.open()), &stages, ID, &FINISH, &mut |_| {}).unwrap();
    assert_eq!(logs, [vec![Op::Info, Op::Query(1), Op::Query(5), Op::Query(6), Op::Query(7), Op::Query(2), Op::Query(4), Op::Query(3), Op::Reset(7)]]);
    assert_eq!(pad.dev.borrow().begins, 3);
}

#[test]
fn never_skip_busy_four_or_three_or_finish_with_busy_main() {
    let _g = guard();
    let stages = fixtures();
    for (busy, committed) in [(4, vec![]), (3, vec![4]), (2, vec![4, 3])] {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().busy = Some(busy);
        assert!(pad.update().is_err());
        assert_eq!(last_fault().unwrap().code, "component-in-use");
        assert_eq!(pad.scenario.borrow().commits, committed);
    }
}

#[test]
fn do_not_overwrite_current_three_or_accept_stale_four() {
    let _g = guard();
    let stages = fixtures();
    let pad = Pad::new(&stages);
    pad.dev.borrow_mut().ver.insert(3, NEW);
    assert!(pad.update().is_err());
    assert_eq!(last_fault().unwrap().code, "inconsistent-stages");
    assert_eq!(pad.dev.borrow().begins, 0);

    let pad = Pad::new(&stages);
    pad.scenario.borrow_mut().lose_four_after_three = true;
    assert!(pad.update().is_err());
    let fault = last_fault().unwrap();
    assert_eq!((fault.code, fault.stage, fault.state), ("not-kept", Some(4), State::StageCommitted));
    assert!(fault.detail.contains("stage 3 commit acknowledged but not yet verified"));
    assert!(fault.advice().contains("Stop. Do not repeat"));
    assert_eq!(pad.scenario.borrow().commits, [4, 3]);
    // A new process has no previous flash counter. It must still stop.
    assert!(pad.update().is_err());
    assert_eq!(pad.scenario.borrow().commits, [4, 3]);
}

#[test]
fn lost_commit_ack_is_uncertain_and_never_restarts_the_update() {
    let _g = guard();
    let stages = fixtures();
    for id in [4, 3, 2] {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().lose_commit_ack = Some(id);
        assert!(pad.update().unwrap_err().contains("after commit"));
        let fault = last_fault().unwrap();
        assert_eq!((fault.stage, fault.state), (Some(id), State::CommitUncertain));
        assert_eq!(fault.json()["controller_state"], "commit-uncertain");
        assert!(fault.advice().contains("Stop."));
        let sc = pad.scenario.borrow();
        assert_eq!(sc.commits.last(), Some(&id));
        assert_eq!(sc.commits.len(), pad.dev.borrow().resets as usize + 1);
    }
}

#[test]
fn final_return_after_main_must_recheck_four_even_when_main_and_three_match() {
    let _g = guard();
    let stages = fixtures();
    let pad = Pad::new(&stages);
    let result = run_update_approved(|n| {
        if n == 3 {
            let mut d = pad.dev.borrow_mut();
            assert_eq!((d.ver[&2], d.ver[&3]), (NEW, NEW));
            assert_eq!(d.ver.insert(4, OLD_4), Some(NEW_4));
        }
        Ok(pad.open())
    }, &stages, ID, &START, &mut |_| {});
    assert!(result.is_err());
    let fault = last_fault().unwrap();
    assert_eq!((fault.code, fault.stage), ("not-kept", Some(4)));
    assert_eq!(pad.scenario.borrow().attempts, [4, 3, 2]);
}

#[test]
fn only_pinned_plans_and_explicit_series_approval_can_begin() {
    let _g = guard();
    let mut stages = fixtures();
    let pad = Pad::new(&stages);
    for id in [None, Some((0x045e, 0x02ea))] {
        assert!(run_update_approved(|_| Ok(pad.open()), &stages, id, &START, &mut |_| {}).is_err());
    }
    for id in [ID, None] {
        assert!(run_update(|_| Ok(pad.open()), &stages, id, &mut |_| {}).is_err());
    }
    assert_eq!(pad.dev.borrow().begins, 0);
    stages.release = series::Release::Other;
    let pad = Pad::new(&stages);
    assert!(pad.update().is_err());
    assert_eq!(pad.dev.borrow().begins, 0);
    let mut stages = fixtures();
    stages.stages[2].addr += 4096;
    let pad = Pad::new(&stages);
    assert!(pad.update().is_err());
    assert_eq!(pad.dev.borrow().begins, 0);
}

#[test]
fn only_complete_start_or_target_tuples_pass_and_the_first_session_must_agree() {
    let _g = guard();
    let stages = fixtures();
    let main_versions = [OLD, NEW, ZERO, (5, 9, 2710), (5, 24, 0)];
    for two in main_versions {
        for four in [OLD_4, NEW_4, ZERO, (5, 9, 329), (5, 24, 0)] {
            for three in main_versions {
                let actual = [two, four, three];
                let allowed = actual == START || actual == FINISH;
                assert_eq!(series::preflight(ID.unwrap(), &stages, &actual).is_ok(), allowed, "{actual:?}");
                let pad = Pad::new(&stages);
                pad.dev.borrow_mut().ver.extend([(2, two), (4, four), (3, three)]);
                if !allowed {
                    assert!(run_update_approved(|_| Ok(pad.open()), &stages, ID, &actual, &mut |_| {}).is_err());
                }
                let approved = if actual == START { FINISH } else { START };
                assert!(run_update_approved(|_| Ok(pad.open()), &stages, ID, &approved, &mut |_| {}).is_err());
                assert_eq!(last_fault().unwrap().code, "inconsistent-stages");
                assert_eq!(pad.dev.borrow().begins, 0, "{actual:?}");
            }
        }
    }
}

#[test]
fn changed_snapshot_before_each_begin_stops_even_if_another_stage_changed() {
    let _g = guard();
    let stages = fixtures();
    for (after_query, stage, attempts) in [
        (3, 2, vec![]), (4, 3, vec![]), (5, 4, vec![]), // 2/3/4 before BEGIN(4)
        (9, 2, vec![4]), (10, 4, vec![4]), (11, 3, vec![4]), // 2/4/3 before BEGIN(3)
        (19, 4, vec![4, 3]), (20, 3, vec![4, 3]), (21, 2, vec![4, 3]), // 4/3/2 before BEGIN(2)
    ] {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().change_after_query = Some((after_query, stage));
        assert!(pad.update().is_err());
        let fault = last_fault().unwrap();
        assert_eq!((fault.code, fault.stage), ("inconsistent-stages", Some(stage)));
        assert_eq!(pad.scenario.borrow().attempts, attempts);
        assert_eq!(pad.dev.borrow().written, 126 * attempts.len() as u32);
    }
}

#[test]
fn only_acknowledged_commits_can_advance_the_snapshot_on_restart() {
    let _g = guard();
    let stages = fixtures();
    for (restart_only, stage, value) in [(true, 4, NEW_4), (true, 3, NEW), (true, 3, (5, 9, 2710)), (false, 2, NEW), (false, 3, NEW), (false, 3, (5, 24, 0))] {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().restart_four = restart_only;
        let r = run_update_approved(|n| {
            if n == 1 { pad.dev.borrow_mut().ver.insert(stage, value); }
            Ok(pad.open())
        }, &stages, ID, &START, &mut |_| {});
        assert!(r.is_err());
        let fault = last_fault().unwrap();
        assert_eq!((fault.code, fault.stage), ("inconsistent-stages", Some(stage)));
        if restart_only {
            assert_eq!(fault.state, State::StageBegun);
        } else if stage == 2 {
            // Fail on the first observed inconsistency, before reading back 4.
            assert_eq!(fault.state, State::StageCommitted);
            assert!(fault.detail.contains("stage 4 commit acknowledged but not yet verified"));
        } else {
            assert_eq!(fault.state, State::EarlierStagesDone);
        }
        assert_eq!(pad.scenario.borrow().attempts, [4]);
    }
}

#[test]
fn partial_shared_stage_is_not_a_valid_starting_point() {
    let _g = guard();
    let stages = fixtures();
    for after in [false, true] {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().interrupt = Some((126 + 6, after));
        assert!(pad.update().is_err());
        assert_eq!(last_fault().unwrap().state, State::StagePartial);
        let addr = stages[2].addr + 5 * 4096;
        let d = pad.dev.borrow();
        assert_eq!(d.ver[&3], ZERO);
        assert_eq!(d.memory[&addr][0], 3);
        assert_eq!(d.memory[&addr][4095], if after { 3 } else { 4 });
        let begins = d.begins;
        drop(d);
        assert!(series::preflight(ID.unwrap(), &stages, &[OLD, NEW_4, ZERO]).is_err());
        assert!(pad.update().is_err());
        assert_eq!(pad.dev.borrow().begins, begins);
        assert_eq!(pad.scenario.borrow().commits, [4]);
    }
}

#[test]
fn damage_detected_by_fresh_hash_stops_before_commit() {
    let _g = guard();
    let stages = fixtures();
    for (i, stage) in [4, 3, 2].into_iter().enumerate() {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().damage_block = Some(i as u32 * 126 + 2);
        assert!(pad.update().is_err());
        let fault = last_fault().unwrap();
        assert_eq!((fault.code, fault.stage, fault.state), ("verify-failed", Some(stage), State::StagePartial));
        assert_eq!(fault.block_addr, Some(if stage == 2 { 0x1000_6000 } else { 0x1002_8000 }));
        assert_eq!(pad.scenario.borrow().attempts, [4, 3, 2][..=i]);
        assert_eq!(pad.scenario.borrow().commits, [4, 3, 2][..i]);
        assert_eq!(pad.dev.borrow().resets as usize, i);
    }
}

#[test]
fn verification_rejects_changed_skipped_padding_and_status_nine_without_resending() {
    let _g = guard();
    let stages = fixtures();
    for refused in [false, true] {
        let pad = Pad::new(&stages);
        let result = run_update_approved(|_| Ok(pad.open()), &stages, ID, &START, &mut |event| {
            if matches!(event, Event::Block { stage: 2, done: 34, .. }) {
                let mut d = pad.dev.borrow_mut();
                if refused { d.k.hash = Some(9); }
                else { d.memory.insert(0x1002_6000, vec![0; 4096]); }
            }
        });
        assert!(result.is_err());
        let f = last_fault().unwrap();
        assert_eq!(f.state, State::StagePartial);
        assert_eq!(f.code, if refused { "not-in-progress" } else { "verify-failed" });
        assert_eq!(f.block_addr, Some(if refused { 0x1000_5000 } else { 0x1002_6000 }));
        assert_eq!(pad.scenario.borrow().commits, [4, 3]);
        assert_eq!(pad.dev.borrow().written, 126 + 126 + 33);
        assert_eq!(pad.dev.borrow().resets, 2);
    }
}

#[test]
fn series_status_9_is_never_auto_restarted() {
    let _g = guard();
    let stages = fixtures();
    for state in [State::StageBegun, State::StagePartial, State::CommitUncertain] {
        let pad = Pad::new(&stages);
        match state {
            State::StageBegun => pad.dev.borrow_mut().k.hash = Some(9),
            State::StagePartial => pad.dev.borrow_mut().k.not_in_progress_at_block = Some(2),
            _ => pad.dev.borrow_mut().k.commit = [5, 9],
        }
        assert!(pad.update().is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.status, f.state, f.stage), ("not-in-progress", Some(9), state, Some(4)));
        assert_eq!(pad.dev.borrow().resets, 0);
        assert_eq!(pad.scenario.borrow().attempts, [4]);
    }
}

#[test]
fn lost_or_changed_device_after_commit_is_not_an_untouched_failure() {
    let _g = guard();
    let stages = fixtures();
    for (n, previous) in [(1, 4), (2, 3), (3, 2)] {
        for missing in [true, false] {
            let pad = Pad::new(&stages);
            let r = run_update_approved(|session| {
                if session == n {
                    if missing { return Err("simulated controller failed to enumerate".into()); }
                    pad.dev.borrow_mut().id = (0x045e, 0x02ea);
                }
                Ok(pad.open())
            }, &stages, ID, &START, &mut |_| {});
            assert!(r.is_err());
            let f = last_fault().unwrap();
            assert_eq!(f.code, if missing { "link-error" } else { "identity-mismatch" });
            assert_eq!((f.state, f.stage), (State::StageCommitted, Some(previous)));
            assert!(f.advice().contains("Stop."));
            assert_eq!(pad.scenario.borrow().commits.len(), n);
        }
    }
}

#[test]
fn failed_reset_is_an_error_on_probe_hand_back_and_every_commit_or_final_check() {
    let _g = guard();
    let stages = fixtures();
    let pad = Pad::new(&stages);
    pad.scenario.borrow_mut().fail_reset = Some(1);
    let result = probe_session_reset(&mut pad.open(), &stages, true, &mut |_| {});
    assert!(result.err().unwrap().contains("simulated reset send failure"));
    assert!(hand_back(&mut pad.open(), &stages).unwrap_err().contains("reset failed"));
    assert_eq!(pad.dev.borrow().begins, 0);
    for n in 1..=4 {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().fail_reset = Some(n);
        assert!(pad.update().unwrap_err().contains("simulated reset send failure"));
        let f = last_fault().unwrap();
        assert_eq!(f.state, State::StageCommitted);
        assert_eq!(f.stage, Some([4, 3, 2, 2][n as usize - 1]));
        assert_eq!(pad.dev.borrow().resets, n - 1);
    }
}

#[test]
fn read_only_preflight_checks_all_three_without_begin() {
    let _g = guard();
    let stages = fixtures();
    let pad = Pad::new(&stages);
    let mut wire = pad.open();
    let result = probe_session_reset(&mut wire, &stages, true, &mut |_| {}).unwrap();
    check_info(result.info.as_ref().unwrap(), ID).unwrap();
    let versions: Vec<_> = result.stages.iter().map(|s| s.ver.unwrap()).collect();
    assert_eq!(versions, START);
    series::preflight(ID.unwrap(), &stages, &versions).unwrap();
    assert!(series::preflight(ID.unwrap(), &stages, &versions[..2]).is_err());
    assert!(series::preflight(ID.unwrap(), &stages, &[OLD, OLD_4, NEW]).is_err());
    let d = pad.dev.borrow();
    assert_eq!((d.begins, d.written, d.resets), (0, 0, 1));
}

#[test]
#[ignore = "requires the Microsoft MERL 5.23.6 image in XPADZAP_FW_DIR; run in release mode"]
fn real_image_interrupt_every_transmitted_block_and_stop() {
    let _g = guard();
    let dir = std::env::var_os("XPADZAP_FW_DIR").expect("set XPADZAP_FW_DIR");
    let name = crate::known::model_for_pid(0x0b12).unwrap().fws.iter()
        .find(|f| (f.major, f.minor, f.build) == NEW).unwrap().file;
    let mut data = std::fs::read(std::path::Path::new(&dir).join(name)).unwrap();
    let stages = plan(&data).unwrap();
    assert!(matches!(stages.release, series::Release::Merl5236));
    let reference = Pad::new(&stages);
    let logs = reference.update().unwrap();
    reference.check_complete();
    // Additional non-erased pages from the PR #1 mismatch pattern. This is
    // a fresh start, not a simulated resume or a dump of the old firmware.
    let peer = Pad::new(&stages);
    for i in 86..115 { peer.dev.borrow_mut().memory.insert(stages[1].addr + i * 4096, vec![0; 4096]); }
    peer.update().unwrap();
    peer.check_complete();
    assert_eq!(peer.dev.borrow().written, 256);
    let blocks = reference.dev.borrow().written;
    assert_eq!(blocks, 227);
    let continued = Pad::new(&stages);
    continued.scenario.borrow_mut().restart_four = true;
    continued.scenario.borrow_mut().zero_on_four_restart = true;
    continued.update().unwrap();
    continued.check_complete();
    assert_eq!(continued.dev.borrow().written, blocks);
    for (n, restarted) in (1..=blocks).flat_map(|n| [(n, false), (n, true)]) {
        for after in [false, true] {
            let pad = Pad::new(&stages);
            pad.scenario.borrow_mut().restart_four = restarted;
            pad.scenario.borrow_mut().zero_on_four_restart = restarted;
            pad.scenario.borrow_mut().interrupt = Some((n, after));
            assert!(pad.update().unwrap_err().contains("simulated disconnect"));
            let fault = last_fault().unwrap();
            assert_eq!(fault.state, State::StagePartial);
            assert!(fault.advice().contains("Stop. Do not repeat"));
            let d = pad.dev.borrow();
            assert_eq!(d.written, if after { n } else { n - 1 });
            assert_eq!(d.pending.unwrap().0, fault.stage.unwrap());
            assert!(d.memory.contains_key(&fault.block_addr.unwrap()));
            // A torn block can leave all old versions visible. A fresh version
            // read alone cannot authorize recovery from this interruption.
            assert_eq!(d.resets as usize, pad.scenario.borrow().commits.len() + usize::from(restarted));
        }
    }
    eprintln!("MERL: {blocks} data blocks, {} simulated interruptions stopped without automatic recovery (with and without BEGIN 4 restart)", blocks * 4);
    // Force all 34 main pages to need DATA, including the expansion page.
    let apps = logs[..2].iter().flatten().filter(|op| matches!(op, Op::Data { .. })).count() as u32;
    for i in 1..=34 {
        for after in [false, true] {
            let pad = Pad::new(&stages);
            for page in 0..34 {
                pad.dev.borrow_mut().memory.insert(stages[0].addr + page * 4096, vec![0xab; 4096]);
            }
            pad.scenario.borrow_mut().interrupt = Some((apps + i, after));
            assert!(pad.update().unwrap_err().contains("simulated disconnect"));
            let f = last_fault().unwrap();
            assert_eq!((f.state, f.stage, f.block_addr), (State::StagePartial, Some(2), Some(stages[0].addr + (i - 1) * 4096)));
            assert_eq!(pad.scenario.borrow().commits, [4, 3]);
            assert_eq!(pad.dev.borrow().resets, 2);
        }
    }
    // The header can be changed without changing any component metadata.
    for index in [16, data.len() - 1] {
        data[index] ^= 1;
        assert!(image::parse(&data).is_ok());
        assert!(plan(&data).is_err());
        data[index] ^= 1;
    }
}

//! Cold-process recovery experiments. All entry points take a simulated Pad,
//! never a caller-supplied Link. Exercise the same snapshot gate as the reserved attempt.
use super::*;

mod gaps;
mod main_only;

fn legacy_stop(plan: &Plan<'_>) -> String {
    let pad = Pad::new(plan);
    pad.scenario.borrow_mut().restart_four = true;
    pad.scenario.borrow_mut().zero_on_four_restart = true;
    trace_reset();
    clear_fault();
    for n in 1..=2 {
        trace_note(&format!("connection {n} open"));
        let mut wire = pad.open();
        let mut traced = Traced { inner: &mut wire };
        let mut s = Session::new(&mut traced);
        // The old branch expected an unchanged snapshot on the second scan.
        let mut update = Update::checked(ID.unwrap(), plan, &START).unwrap();
        let result = run_session(&mut s, plan, &mut update, &mut |_| {});
        if n == 1 {
            assert!(matches!(result, Ok(End::Reboot { stage_index: 1, flashed: false })));
        } else {
            assert!(matches!(result, Err(ref e) if e == recovery::STOP));
            trace_note(&format!("STOPPED: {}", recovery::STOP));
        }
    }
    assert_eq!(pad.dev.borrow().written, 0);
    // The in-memory fake can emit several records in the same microsecond;
    // the legacy trace sorter puts packets before notes on ties. Place the
    // connection/busy notes explicitly at the recorded protocol boundaries.
    let mut text = String::new();
    let mut session = 0;
    let mut busy = false;
    for row in trace_text().lines() {
        let (time, payload) = row.trim_start().split_once(' ').unwrap();
        if payload.starts_with("# connection") || payload.starts_with("# stage 2") { continue; }
        if payload.starts_with("< 0220") {
            session += 1;
            text.push_str(&format!("{time} # connection {session} open\n"));
            continue;
        }
        if busy && payload.starts_with("> 0c30") {
            text.push_str(&format!("{time} # stage 2 is in use; rechecking all parts before stage 4\n"));
            busy = false;
        }
        if payload.starts_with("< 0c30") && payload.ends_with("020204") { busy = true; }
        text.push_str(row);
        text.push('\n');
    }
    text
}

#[test]
fn legacy_replay_requires_two_complete_sessions_without_other_commands() {
    let _g = guard();
    let plan = fixtures();
    let text = legacy_stop(&plan);
    assert!(recovery::matches_stop(&plan, &text));
    for line in text.lines() {
        let missing = text.replacen(&format!("{line}\n"), "", 1);
        assert!(!recovery::matches_stop(&plan, &missing));
    }
    for bad in [text.replace("connection 2", "connection 3"), text.replace(" > ", " < "),
                text.replace("# STOPPED", "> 0c30000105\n 10.000000 # STOPPED"),
                text.replace("< 0c30", "< zz30"), format!("{text} 99.000000 > 0c30000105\n")] {
        assert!(!recovery::matches_stop(&plan, &bad));
    }
}

fn image_file() -> (&'static str, Vec<u8>) {
    let dir = std::env::var_os("XPADZAP_FW_DIR").expect("set XPADZAP_FW_DIR");
    let name = crate::known::model_for_pid(0x0b12).unwrap().fws.iter()
        .find(|f| (f.major, f.minor, f.build) == NEW).unwrap().file;
    (name, std::fs::read(std::path::Path::new(&dir).join(name)).unwrap())
}

// Deliberately no generic open function: reconstruct only in the simulator.
fn rehearse(pad: &Pad<'_>) -> Result<Vec<Vec<Op>>, String> {
    let previous = recovery::legacy_update(pad.stages, &series::RESTARTED_FOUR)?;
    update_sessions(|_| Ok(pad.open()), pad.stages, previous, &mut |_| {})
}

#[test]
#[ignore = "private MERL image; verified two-block prefix and fault cases"]
fn continuation_requires_both_prefix_hashes_even_after_restart() {
    let _g = guard();
    let (_, data) = image_file();
    let plan = plan(&data).unwrap();
    let four = &plan[1];
    for restart in [false,true] {
        for mask in 0..4 {
            let pad = Pad::new(&plan);
            pad.dev.borrow_mut().ver.insert(3, ZERO);
            pad.scenario.borrow_mut().restart_four = restart;
            for (i, bytes) in four.data.chunks_exact(4096).take(2).enumerate() {
                let mut content = bytes.to_vec();
                if mask & (1<<i) == 0 { content[0] ^= 1; }
                pad.dev.borrow_mut().memory.insert(four.addr + i as u32 * 4096, content);
            }
            let mut u = recovery::legacy_update(&plan, &series::RESTARTED_FOUR).unwrap();
            u.require_four_prefix = 2;
            let result = update_sessions(|_| Ok(pad.open()), &plan, u, &mut |_| {});
            if mask != 3 {
                assert!(result.is_err());
                assert_eq!(last_fault().unwrap().code, "prefix-mismatch");
                assert_eq!(pad.dev.borrow().written, 0);
                assert!(pad.scenario.borrow().commits.is_empty());
            } else {
                let logs = result.unwrap();
                assert_eq!(pad.dev.borrow().written, 225);
                let writes: Vec<_> = logs.iter().flatten().filter_map(|op| match op { Op::Data {addr,..}=>Some(*addr),_=>None }).collect();
                assert_eq!(writes.first(), Some(&(four.addr+8192)));
                check_return(&pad);
            }
        }
    }
}

#[test]
#[ignore = "requires private MERL image"]
fn verified_prefix_interruptions_never_restart_a_write() {
    let _g = guard();
    let (_, data) = image_file();
    let plan = plan(&data).unwrap();
    let four = &plan[1];
    for n in 1..=225 {
        for after in [false,true] {
            let pad = Pad::new(&plan);
            pad.dev.borrow_mut().ver.insert(3, ZERO);
            pad.scenario.borrow_mut().interrupt = Some((n,after));
            for (i, chunk) in four.data.chunks_exact(4096).take(2).enumerate() {
                pad.dev.borrow_mut().memory.insert(four.addr+4096*i as u32,chunk.to_vec());
            }
            let mut u = recovery::legacy_update(&plan, &series::RESTARTED_FOUR).unwrap();
            u.require_four_prefix = 2;
            let err = update_sessions(|_| Ok(pad.open()), &plan, u, &mut |_| {}).unwrap_err();
            assert!(err.contains("simulated disconnect"));
            let d = pad.dev.borrow();
            assert_eq!(d.written, if after { n } else { n - 1 });
            assert_eq!(d.resets as usize, pad.scenario.borrow().commits.len());
            assert_eq!(last_fault().unwrap().state, State::StagePartial);
        }
    }
}

// PR #1 run 2 skipped ordinals 1..5 and 116..125. The erased simulator
// otherwise also skips 87..115. Model mismatches, not the peer's bytes.
fn peer_mismatches(pad: &Pad<'_>) {
    for n in 87..=115 {
        pad.dev.borrow_mut().memory.insert(pad.stages[1].addr + (n - 1) * 4096, vec![0; 4096]);
    }
}

fn check_return(pad: &Pad<'_>) {
    let mut wire = pad.open();
    assert_eq!(wire.usb_bcd(), Some(0x0517));
    let (probe, reset) = probe_session_checked(&mut wire, pad.stages, true, ID, &mut |_| {}).unwrap();
    assert!(probe.error.is_none() && reset.is_ok());
    assert!(probe.stages.iter().map(|s| (s.stage, s.ver)).eq([(2, Some(NEW)), (4, Some(NEW_4)), (3, Some(NEW))]));
    pad.check_complete();
}

#[test]
#[ignore = "requires private MERL image; optionally read-only mounted prior records"]
fn journal_bound_cold_start_rehearsal() {
    let _g = guard();
    let (name, data) = image_file();
    let prior = plan(&data).unwrap();
    let body = legacy_stop(&prior);
    let plan = crate::api::recovery::rehearsal_plan(name, &data, &body);
    for bad in [START, [OLD, NEW_4, ZERO], [NEW, NEW_4, NEW], [ZERO; 3]] {
        assert!(recovery::legacy_update(&plan, &bad).is_err());
    }
    for n in 1..=227 {
        for after in [false, true] {
            let pad = Pad::new(&plan);
            pad.dev.borrow_mut().ver.insert(3, ZERO);
            pad.scenario.borrow_mut().interrupt = Some((n, after));
            assert!(rehearse(&pad).unwrap_err().contains("simulated disconnect"));
            assert_eq!(last_fault().unwrap().state, State::StagePartial);
            let d = pad.dev.borrow();
            assert_eq!(d.written, if after { n } else { n - 1 });
            assert_eq!(d.resets as usize, pad.scenario.borrow().commits.len());
        }
    }
    let restarted = Pad::new(&plan);
    restarted.dev.borrow_mut().ver.insert(3, ZERO);
    restarted.scenario.borrow_mut().restart_four = true;
    rehearse(&restarted).unwrap();
    assert_eq!(restarted.scenario.borrow().attempts, [2, 4, 2, 4, 3, 2]);
    check_return(&restarted);
    let accepted = Pad::new(&plan);
    accepted.dev.borrow_mut().ver.insert(3, ZERO);
    accepted.scenario.borrow_mut().accept_main = true;
    assert!(rehearse(&accepted).is_err());
    assert_eq!(accepted.scenario.borrow().attempts, [2]);
    assert_eq!(accepted.dev.borrow().written, 0);
    for (stage, version) in [(2, NEW), (4, NEW_4), (3, OLD), (3, NEW)] {
        let pad = Pad::new(&plan);
        pad.dev.borrow_mut().ver.extend([(3, ZERO), (stage, version)]);
        assert!(rehearse(&pad).is_err());
        assert!(pad.scenario.borrow().attempts.is_empty());
    }
    for (failure, peer) in [(Some(4), true), (Some(3), true), (None, false), (None, true)] {
        let pad = Pad::new(&plan);
        if peer { peer_mismatches(&pad); }
        pad.dev.borrow_mut().ver.insert(3, ZERO);
        pad.scenario.borrow_mut().lose_sixth_hash = failure;
        let result = rehearse(&pad);
        if let Some(stage) = failure {
            assert!(result.unwrap_err().contains("sixth hash"));
            let f = last_fault().unwrap();
            assert_eq!((f.state, f.stage, f.block_addr), (State::StagePartial, Some(stage), Some(0x1002c000)));
            let attempts = pad.scenario.borrow().attempts.clone();
            assert!(pad.update().is_err());
            assert_eq!(pad.scenario.borrow().attempts, attempts, "normal updates cannot resume a partial write");
        } else {
            let logs = result.unwrap();
            assert_eq!(pad.scenario.borrow().attempts, [2, 4, 3, 2]);
            assert_eq!(logs.last().unwrap(), &[Op::Info, Op::Query(2), Op::Query(4), Op::Query(3), Op::Reset(7)]);
            assert_eq!(pad.dev.borrow().written, if peer { 256 } else { 227 });
            check_return(&pad);
            eprintln!("Offline cold start: {} simulated data blocks, commits 4/3/2, final component scan matched", pad.dev.borrow().written);
        }
    }
}

// Reconstruct PR #1's reported three runs, separately from our stricter
// policy. The peer traces stop at the sixth HASH in each shared component.
// Their third run is a summary log, not proof of the physical storage layout.
fn peer_session(pad: &Pad<'_>, before: [Version; 3], index: usize) -> Result<(), String> {
    let mut wire = pad.open();
    let mut s = Session::new(&mut wire);
    s.ts = false;
    s.wait_announce()?;
    s.power_on()?;
    s.led()?;
    s.info(ID)?;
    for (part, version) in pad.stages.iter().zip(before) { assert_eq!(s.query(part.stage)?, version); }
    if index != 0 {
        assert_eq!(s.query(2)?, OLD);
        assert_eq!(s.begin(&pad.stages[0])?, 4);
    }
    let part = &pad.stages[index];
    assert_eq!(s.query(part.stage)?, before[index]);
    let status = s.begin(part)?;
    if status == 3 { return s.reset_and_linger(); }
    assert_eq!(status, 0);
    for n in 0..part.data.len()/4096 {
        assert!(matches!(s.block(part, n, false)?, Block::Written | Block::Skipped));
    }
    assert!(s.commit()?);
    s.reset_and_linger()
}

#[test]
#[ignore = "requires the private Microsoft MERL 5.23.6 image"]
fn peer_three_runs_with_two_sixth_hash_losses_are_not_one_clean_restart() {
    let _g = guard();
    let (_, data) = image_file();
    let stages = plan(&data).unwrap();
    let pad = Pad::new(&stages);
    clear_fault();
    let zero = [OLD, OLD_4, ZERO];
    let post_four = [OLD, NEW_4, ZERO];
    peer_mismatches(&pad);
    pad.scenario.borrow_mut().restart_four = true;
    pad.scenario.borrow_mut().zero_on_four_restart = true;
    peer_session(&pad, START, 1).unwrap();
    assert_eq!(pad.dev.borrow().written, 0);
    pad.scenario.borrow_mut().lose_sixth_hash = Some(4);
    assert!(peer_session(&pad, zero, 1).unwrap_err().contains("sixth hash"));
    assert_eq!(pad.dev.borrow().written, 5);
    assert!(series::preflight(ID.unwrap(), &stages, &zero).is_err());
    peer_session(&pad, zero, 1).unwrap();
    assert_eq!(pad.dev.borrow().written, 5 + 111, "five already stored and ten erased blocks skipped");
    pad.scenario.borrow_mut().lose_sixth_hash = Some(3);
    assert!(peer_session(&pad, post_four, 2).unwrap_err().contains("sixth hash"));
    assert_eq!(pad.dev.borrow().written, 5 + 111 + 5);
    assert!(series::preflight(ID.unwrap(), &stages, &post_four).is_err());
    peer_session(&pad, post_four, 2).unwrap();
    peer_session(&pad, [OLD, NEW_4, NEW], 0).unwrap();
    assert_eq!(pad.scenario.borrow().attempts, [2, 4, 2, 4, 2, 4, 2, 3, 2, 3, 2]);
    assert_eq!(pad.dev.borrow().written, 256);
    check_return(&pad);
}

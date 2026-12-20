//! Synthetic checked sessions, distinct from the historical One S operation replays.
use super::*;
use std::{cell::RefCell, rc::Rc};

const OLD: Version = (3, 1, 1221);
const OLD_4: Version = (3, 1, 152);
const NEW: Version = (5, 23, 6);
const NEW_4: Version = (5, 23, 330);
const UP: [Version; 3] = [OLD_4, OLD, OLD];
const DOWN: [Version; 3] = [NEW, NEW_4, NEW];

fn one_s(up: bool) -> Vec<PlanStage<'static>> {
    static MAIN: [u8; 0x22000] = [2; 0x22000];
    static FOUR: [u8; 0x82000] = [4; 0x82000];
    static THREE: [u8; 0x82000] = [3; 0x82000];
    let (addr, len, main, ver, ver4) = if up { (0x1002_7000, 0x7e000, 0x22000, NEW, NEW_4) }
        else { (0x1002_3000, 0x82000, 0x1e000, OLD, OLD_4) };
    let two = PlanStage { stage: 2, addr: 0x1000_5000, len: main, ver, data: &MAIN[..main as usize] };
    let four = PlanStage { stage: 4, addr, len, ver: ver4, data: &FOUR[..len as usize] };
    let three = PlanStage { stage: 3, addr, len, ver, data: &THREE[..len as usize] };
    if up { vec![four, three, two] } else { vec![two, four, three] }
}

fn device(stages: &[PlanStage], source: &[Version]) -> Rc<RefCell<Dev>> {
    let dev = fake_dev(stages, OLD, Knobs::ok());
    dev.borrow_mut().ver.extend(stages.iter().zip(source).map(|(s, &v)| (s.stage, v)));
    dev
}

#[test]
fn one_s_checked_sessions_revalidate_info_and_all_components_in_both_orders() {
    let _g = guard();
    for (up, source) in [(true, UP), (false, DOWN)] {
        let stages = one_s(up);
        let dev = device(&stages, &source);
        dev.borrow_mut().k.unknown_begin_once = true;
        let logs = run_update_checked(|n| {
            if n == if up { 2 } else { 3 } { dev.borrow_mut().ver.insert(3, INCOMPLETE); }
            Ok(Fake::open(&dev))
        }, &stages, ONE_S, &source, &mut |_| {}).unwrap();
        assert_eq!(logs.len(), 5);
        for log in &logs {
            assert_eq!(log[0], Op::Info);
            assert_eq!(log[1..4], stages.iter().map(|s| Op::Query(s.stage)).collect::<Vec<_>>());
        }
        assert_eq!(logs.iter().flatten().filter(|o| **o == Op::Commit).count(), 3);
        assert!(stages.iter().all(|s| dev.borrow().ver[&s.stage] == s.ver));
    }
}

#[test]
fn one_s_rejects_unrelated_or_missing_descriptors_and_changes_without_commit() {
    let _g = guard();
    let stages = one_s(true);
    for (at, bcd, begins) in [(0, Some(0x0517), 0), (1, Some(0x0517), 1), (1, None, 1),
                              (2, Some(0x0518), 2), (4, Some(0x0301), 4)] {
        let dev = device(&stages, &UP);
        dev.borrow_mut().k.unknown_begin_once = true;
        let result = run_update_checked(|n| {
            let mut wire = Fake::open(&dev);
            if n == at { wire.bcd = bcd; }
            Ok(wire)
        }, &stages, ONE_S, &UP, &mut |_| {});
        assert!(result.is_err(), "session {at}");
        assert_eq!(last_fault().unwrap().code, "inconsistent-stages");
        assert_eq!(dev.borrow().begins, begins);
    }
}

#[test]
fn mixed_one_s_descriptor_cannot_change_on_a_restart_only_begin_three() {
    let _g = guard();
    let stages = one_s(true);
    let dev = device(&stages, &UP);
    let result = run_update_checked(|n| {
        dev.borrow_mut().k.begin = if n == 1 { 3 } else { 0 };
        let mut wire = Fake::open(&dev);
        if n == 2 { wire.bcd = Some(0x0517); }
        Ok(wire)
    }, &stages, ONE_S, &UP, &mut |_| {});
    assert!(result.unwrap_err().contains("outside an acknowledged transition"));
    assert_eq!(dev.borrow().begins, 2);
}

#[test]
fn restart_only_begin_four_cannot_change_model_or_any_part_of_the_approved_source() {
    let _g = guard();
    let stages = one_s(true);
    for (stage, value) in [(4, (3, 1, 153)), (4, NEW_4), (3, INCOMPLETE), (2, (3, 1, 1222)), (2, NEW), (0, OLD)] {
        let dev = device(&stages, &UP);
        dev.borrow_mut().k.unknown_begin_once = true;
        let result = run_update_checked(|n| {
            if n == 1 {
                if stage == 0 { dev.borrow_mut().id = series::SERIES; }
                else { dev.borrow_mut().ver.insert(stage, value); }
            }
            Ok(Fake::open(&dev))
        }, &stages, ONE_S, &UP, &mut |_| {});
        assert!(result.is_err());
        let f = last_fault().unwrap();
        if stage == 0 { assert_eq!(f.code, "identity-mismatch"); }
        else { assert_eq!((f.code, f.stage), ("inconsistent-stages", Some(stage))); }
        assert_eq!(f.state, State::Untouched);
        let d = dev.borrow();
        assert_eq!((d.begins, d.written, d.resets), (1, 0, 1));
    }
}

#[test]
fn after_commit_no_unapproved_component_transition_can_start_another_stage_or_finish() {
    let _g = guard();
    let stages = one_s(true);
    for (at, stage, value) in [(1, 2, NEW), (1, 3, NEW), (1, 3, (3, 1, 1222)), (2, 2, NEW), (2, 4, OLD_4), (3, 3, OLD)] {
        let dev = device(&stages, &UP);
        let r = run_update_checked(|n| {
            if n == at { dev.borrow_mut().ver.insert(stage, value); }
            Ok(Fake::open(&dev))
        }, &stages, ONE_S, &UP, &mut |_| {});
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!(f.stage, Some(stage));
        assert_ne!(f.state, State::Untouched);
        assert_eq!(dev.borrow().begins as usize, at);
    }
}

#[test]
fn zero_and_mixed_one_s_tuples_are_refused_before_any_write_even_when_two_comes_first() {
    let _g = guard();
    for up in [true, false] {
        let stages = one_s(up);
        for two in [NEW, OLD, INCOMPLETE] {
            for four in [NEW_4, OLD_4, INCOMPLETE] {
                for three in [NEW, OLD, INCOMPLETE] {
                    let source = if up { [four, three, two] } else { [two, four, three] };
                    let complete = [two, four, three] == DOWN || [four, three, two] == UP;
                    assert_eq!(series::preflight(ONE_S, &stages, &source).is_ok(), complete);
                    if complete { continue; }
                    let r = run_update_checked(|_| -> Result<Fake, String> { panic!("must refuse before opening") },
                        &stages, ONE_S, &source, &mut |_| {});
                    assert!(r.is_err());
                    assert_eq!(last_fault().unwrap().state, State::Untouched);
                }
            }
        }
        let versions: Vec<_> = stages.iter().map(|s| s.ver).collect();
        let dev = device(&stages, &versions);
        let logs = run_update_checked(|_| Ok(Fake::open(&dev)), &stages, ONE_S, &versions, &mut |_| {}).unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(dev.borrow().begins, 0);
    }
}

#[test]
fn one_s_start_rejects_impossible_descriptor_or_confirmation_before_resetting_preflight() {
    for (bcd, main, other) in [(0x0301, OLD, NEW), (0x0517, NEW, OLD)] {
        assert!(check_one_s_start(ONE_S, bcd, None).is_ok());
        assert!(check_one_s_start(ONE_S, bcd, Some(main)).is_ok());
        assert!(check_one_s_start(ONE_S, bcd, Some(other)).is_err());
        assert!(check_one_s_start(ONE_S, bcd, Some((main.0, main.1, main.2 + 1))).is_err());
    }
    for bcd in [0, 0x0302, 0x0509, 0x0518] {
        assert!(check_one_s_start(ONE_S, bcd, None).is_err());
        assert!(check_one_s_start(ONE_S, bcd, Some(NEW)).is_err());
    }
    assert!(check_one_s_start(series::SERIES, 0x0509, None).is_ok());
}

#[test]
fn one_s_requires_a_known_plan_before_open_even_without_a_shared_range() {
    let _g = guard();
    for (up, source, target) in [(true, UP, NEW), (false, DOWN, OLD)] {
        assert_eq!(known_one_s_target(&one_s(up)), Some(target));
        for case in ["missing 2", "missing 4", "missing 3", "disjoint", "new target", "short payload"] {
            let mut stages = one_s(up);
            let mut versions = source.to_vec();
            match case {
                "disjoint" => {
                    for s in stages.iter_mut().filter(|s| s.stage != 2) {
                        if s.stage == 3 { s.addr += 4096; }
                        s.len = 4096;
                        s.data = &s.data[..4096];
                    }
                }
                "new target" => for s in &mut stages { s.ver.1 += 1; },
                "short payload" => stages[0].data = &stages[0].data[..4096],
                _ => {
                    let i = stages.iter().position(|s| format!("missing {}", s.stage) == case).unwrap();
                    stages.remove(i);
                    versions.remove(i);
                }
            }
            assert_eq!(known_one_s_target(&stages), None, "{case}");
            assert!(series::preflight(ONE_S, &stages, &versions).is_err(), "{case}");
            let result = run_update_checked::<Fake>(|_| panic!("opened for {case}"), &stages, ONE_S, &versions, &mut |_| {});
            assert!(result.is_err());
            let fault = last_fault().unwrap();
            assert_eq!((fault.code, fault.state), ("inconsistent-stages", State::Untouched));
        }
    }
}

#[test]
fn unverified_models_never_open_a_writer_even_for_a_single_component_change() {
    let _g = guard();
    let stages = one_s(true);
    for pid in [0x0b00, 0x0b0a] {
        for three in [(5, 23, 7), OLD] {
            let result = run_update_checked::<Fake>(|_| panic!("opened an unverified writer"), &stages,
                (0x045e, pid), &[NEW_4, three, NEW], &mut |_| {});
            assert!(result.unwrap_err().contains("no model-specific write policy"));
        }
    }
}

#[test]
fn zero_three_is_limited_to_known_one_s_transitions_and_exact_shared_layout() {
    let _g = guard();
    for change in ["model", "source", "target", "layout", "order", "duplicate"] {
        let mut stages = one_s(true);
        let mut source = UP;
        let mut id = ONE_S;
        match change {
            "model" => id = (0x045e, 0x0b00),
            "source" => source[0].2 += 1,
            "target" => stages[0].ver.2 += 1,
            "layout" => stages[1].addr += 4096,
            "order" => stages.swap(1, 2),
            _ => stages[2].stage = 4,
        }
        assert_eq!(series::preflight(id, &stages, &source).is_ok(), change == "model");
        let dev = device(&stages, &source);
        dev.borrow_mut().id = id;
        let r = run_update_checked(|n| {
            if n == 1 { dev.borrow_mut().ver.insert(3, INCOMPLETE); }
            Ok(Fake::open(&dev))
        }, &stages, id, &source, &mut |_| {});
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!(f.code, "inconsistent-stages");
        assert_eq!(f.state, State::Untouched);
        assert_eq!(dev.borrow().begins, 0);
    }
}

#[test]
fn first_stage_three_observation_after_four_is_frozen_across_restart_only_begin() {
    let _g = guard();
    let stages = one_s(true);
    for (first, second) in [(INCOMPLETE, OLD), (OLD, INCOMPLETE)] {
        let dev = device(&stages, &UP);
        let r = run_update_checked(|n| {
            if n > 0 {
                let mut d = dev.borrow_mut();
                d.ver.insert(3, if n == 1 { first } else { second });
                d.k.begin = if n == 1 { 3 } else { 0 };
            }
            Ok(Fake::open(&dev))
        }, &stages, ONE_S, &UP, &mut |_| {});
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.stage), ("inconsistent-stages", Some(3)));
        assert_eq!(dev.borrow().begins, 2);
    }
}

#[test]
fn one_s_graceful_stop_during_four_finishes_and_checks_three_but_never_begins_two() {
    let _g = guard();
    let stop = StopRequest;
    let stages = one_s(true);
    let dev = device(&stages, &UP);
    let mut checked_three = false;
    let r = run_update_checked(|n| {
        if n == 1 { dev.borrow_mut().ver.insert(3, INCOMPLETE); }
        Ok(Fake::open(&dev))
    }, &stages, ONE_S, &UP, &mut |event| match event {
        Event::Block { stage: 4, done: 1, .. } => stop.request(),
        Event::Matched(3) => checked_three = true,
        _ => {}
    });
    assert!(r.is_err() && checked_three);
    let f = last_fault().unwrap();
    assert_eq!((f.code, f.stage, f.state), ("stopped", Some(3), State::StageCommitted));
    let d = dev.borrow();
    assert_eq!((d.begins, d.ver[&4], d.ver[&3], d.ver[&2]), (2, NEW_4, NEW, OLD));
}

#[test]
fn status_nine_after_a_skip_or_commit_always_stops_even_if_versions_now_match() {
    let _g = guard();
    let (a, b) = synthetic();
    let stages = fplan(&a, &b);
    for after_skip in [true, false] {
        let dev = fake_dev(&stages, OLD, Knobs::ok());
        if after_skip { dev.borrow_mut().memory.insert(stages[0].addr, a[..4096].to_vec()); }
        let r = run_synthetic_update(|n| {
            assert_eq!(n, 0);
            Ok(Fake::open(&dev))
        }, &stages, ONE_S, &[OLD; 2], &mut |event| {
            if let Event::Block { done: 1, .. } = event {
                let mut d = dev.borrow_mut();
                for s in &stages { d.ver.insert(s.stage, s.ver); }
                if after_skip { d.k.hash = Some(9); } else { d.k.commit = [5, 9]; }
            }
        });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.status, f.stage), ("not-in-progress", Some(9), Some(2)));
        assert_eq!(f.state, if after_skip { State::StageBegun } else { State::CommitUncertain });
        let d = dev.borrow();
        assert_eq!((d.resets, d.written), (0, if after_skip { 0 } else { 2 }));
    }
}

use super::*;

fn controller(address: u8) -> usb::Found {
    usb::Found { bus: 1, ports: vec![2], address, vid: 0x045e, pid: 0x0b12, bcd: 0x0517,
        product: None, readable: true, serial: Some("test-a".into()) }
}

fn stages() -> Vec<proto::PlanStage<'static>> {
    [(2, 6), (4, 330), (3, 6)].into_iter().map(|(stage, build)| proto::PlanStage {
        stage, addr: 0, len: 0, ver: (5, 23, build), data: &[],
    }).collect()
}

fn readback() -> Readback {
    let probe = proto::ProbeResult {
        info: Some(vec![0, 0, 2, 0, 0x5e, 0x04, 0x12, 0x0b]), error: None,
        stages: stages().iter().map(|s| proto::ProbeStage {
            stage: s.stage, raw: vec![], ver: Some(s.ver), expected: s.ver,
        }).collect(),
    };
    Readback { probe, reset: Ok(()), returned: Ok(controller(7)) }
}

fn series_source(address: u8) -> usb::Found { usb::Found { bcd: 0x0509, ..controller(address) } }

fn source_readback() -> Readback {
    let mut read = readback();
    read.returned = Ok(series_source(7));
    let info = read.probe.info.as_mut().unwrap();
    info.resize(60, 0);
    info[8..12].copy_from_slice(&4096u32.to_le_bytes());
    for (part, build) in read.probe.stages.iter_mut().zip([2709, 328, 2709]) {
        part.ver = Some((5, 9, build));
        part.raw = vec![1, 0, part.stage as u8, 0, 0, 0, 5, 0, 9, 0];
        part.raw.extend(build.to_le_bytes());
    }
    read
}

#[test]
fn confirmation_requires_protection_but_diagnostics_still_report_the_version() {
    let mut result = json!({"ok":true, "version":"5.9.2709", "restored":true});
    check_confirmation_storage(&mut result, || panic!("ordinary checks must not prepare storage"));
    result["identity"] = json!("proof");
    check_confirmation_storage(&mut result, || Ok(()));
    assert_eq!(result["identity"], "proof");
    check_confirmation_storage(&mut result, || Err(std::io::Error::other("storage unavailable")));
    assert_eq!(result, json!({"ok":true, "version":"5.9.2709", "restored":true, "protection_unavailable":true}));
}

#[test]
fn version_result_series_confirmation_binds_the_exact_source_and_returned_device() {
    let selection = DeviceSelection::parse("1:5:045e:0b12:5.9").unwrap();
    for (selected, confirm) in [(None, false), (Some(selection), false), (Some(selection), true)] {
        let result = version_result(&[series_source(5)], selected, confirm, |d, plan| {
            assert_eq!(d.address, 5);
            assert!(plan.iter().map(|s| s.stage).eq([2, 4, 3]));
            Ok(source_readback())
        });
        assert!(result["ok"] == true && result["restored"] == true && result["unfinished"] == false);
        assert!(result["code"] == "MERL" && result["bus"] == 1 && result["address"] == 7);
        assert_eq!(result["parts"], json!([{"stage":2,"version":"5.9.2709"}, {"stage":4,"version":"5.9.328"},
            {"stage":3,"version":"5.9.2709"}]));
        if confirm && cfg!(feature = "flash") {
            let proof = result["identity"].as_str().unwrap();
            assert_eq!(proof.len(), 96);
            let args = ["fw", "--expect", "5.23.6", "--confirmed-device", "1:7:0b12:5.9.2709:stdin-v1",
                "--allow-unverified", "--experimental-series-1914"];
            let c = crate::parse_flash_with_input(&args, proof.as_bytes()).unwrap().confirmation.unwrap();
            assert!(c.matches(&series_source(7)));
            for other in [series_source(5), controller(7), one_s(7),
                usb::Found { bus: 2, ..series_source(7) },
                usb::Found { ports: vec![3], ..series_source(7) },
                usb::Found { serial: None, ..series_source(7) },
                usb::Found { serial: Some("another".into()), ..series_source(7) },
            ] {
                assert!(!c.matches(&other));
            }
        } else {
            assert!(result.get("identity").is_none());
        }
    }
}

#[test]
fn series_confirmation_rejects_short_info_wrong_protocol_and_extended_source_replies() {
    let selected = DeviceSelection::parse("1:5:045e:0b12:5.9");
    for case in 0..6 {
        let mut read = source_readback();
        let info = read.probe.info.as_mut().unwrap();
        match case {
            0 => info.truncate(8),
            1 => info[2] = 1,
            2 => info[9] = 8,
            i => read.probe.stages[i - 3].raw.push(0),
        }
        let result = version_result(&[series_source(5)], selected, true, |_, _| Ok(read));
        assert!(result["ok"] == false && result["restored"] == true && result.get("identity").is_none());
    }
}

#[test]
fn version_result_series_never_confirms_current_unknown_partial_or_unrestored_devices() {
    let target = DeviceSelection::parse("1:5:045e:0b12:5.23");
    let current = version_result(&[controller(5)], target, true, |_, _| Ok(readback()));
    assert!(current["ok"] == true && current["unfinished"] == false && current.get("identity").is_none());
    let selected = DeviceSelection::parse("1:5:045e:0b12:5.9");
    let check = |read| version_result(&[series_source(5)], selected, true, |_, _| Ok(read));
    for (i, wrong) in [(0, (5, 9, 2708)), (1, (5, 9, 329)), (2, (0, 0, 0)), (2, (5, 23, 6))] {
        let mut read = source_readback();
        read.probe.stages[i].ver = Some(wrong);
        let result = check(read);
        assert!(result["unfinished"] == true && result.get("identity").is_none());
    }
    let mut missing = source_readback();
    missing.probe.stages.pop();
    let mut failed = source_readback();
    failed.probe.error = Some("query failed".into());
    for read in [missing, failed, Readback { reset: Err("failed reset".into()), ..source_readback() },
        Readback { returned: Err("no input".into()), ..source_readback() }] {
        let result = check(read);
        assert!(result["ok"] == false && result.get("identity").is_none());
    }
    for replacement in [controller(7), series_source(0), usb::Found { serial: None, ..series_source(7) },
        usb::Found { serial: Some("other".into()), ..series_source(7) }, usb::Found { ports: vec![3], ..series_source(7) },
        usb::Found { readable: false, ..series_source(7) }, usb::Found { bus: 2, ..series_source(7) }] {
        let result = check(Readback { returned: Ok(replacement), ..source_readback() });
        assert!(result.get("identity").is_none());
    }
}

#[test]
fn check_series_options_requires_device_specific_consent_and_serial_before_writing() {
    let target = (5, 23, 6);
    let d = controller(5);
    assert!(check_series_options(&d, target, true, false, false, true).is_ok());
    assert!(check_series_options(&d, target, true, false, false, false).is_err());
    assert!(check_series_options(&d, target, false, false, false, true).is_err());
    assert!(check_series_options(&d, target, true, true, false, true).is_err());
    assert!(check_series_options(&d, (5, 13, 3146), true, false, false, true).is_err());
    for (bcd, supported) in [(0x0509, true), (0x0517, true), (0x050d, false), (0, false)] {
        let pad = usb::Found { bcd, ..controller(5) };
        assert_eq!(check_series_options(&pad, target, true, false, false, true).is_ok(), supported);
    }
    let cret = usb::Found { pid: 0x02ea, ..controller(5) };
    assert!(check_series_options(&cret, target, true, false, false, true).is_err());
    assert!(check_series_options(&cret, target, false, false, false, false).is_ok());
    for serial in [None, Some(String::new()), Some(" \n".into())] {
        let missing = usb::Found { serial, ..controller(5) };
        assert!(check_series_options(&missing, target, true, false, false, true).is_err());
        assert!(check_series_options(&missing, target, true, false, true, false).is_ok());
    }
}

#[test]
fn every_write_requires_readable_serial_and_topology_but_dry_runs_do_not() {
    for model in known::MODELS.iter().filter(|m| m.level != known::Level::Unsupported) {
        let acceptable = |d: &usb::Found, dry_run| {
            check_series_options(d, (5, 23, 6), true, false, dry_run, d.pid == 0x0b12)
        };
        let good = usb::Found { pid: model.pid, ..controller(5) };
        assert_eq!(acceptable(&good, false).is_ok(), matches!(good.pid, 0x02ea | 0x0b12));
        for mut bad in [
            usb::Found { serial: None, ..controller(5) },
            usb::Found { serial: Some(String::new()), ..controller(5) },
            usb::Found { serial: Some(" \n".into()), ..controller(5) },
            usb::Found { readable: false, ..controller(5) },
            usb::Found { bus: 0, ..controller(5) }, controller(0), controller(128),
            usb::Found { ports: vec![], ..controller(5) },
            usb::Found { ports: vec![1, 0], ..controller(5) },
        ] {
            bad.pid = model.pid;
            assert!(acceptable(&bad, false).is_err());
            assert!(check_write_return(&good, &bad).is_err());
            if bad.serial.is_none() { assert!(acceptable(&bad, true).is_ok()); }
        }
    }
}

fn one_s(address: u8) -> usb::Found { usb::Found { pid: 0x02ea, ..controller(address) } }

#[test]
fn serial_less_one_s_replacement_never_passes_the_pre_begin_gates() {
    let original = usb::Found { serial: None, ..one_s(5) };
    let mut read = readback();
    read.returned = Ok(usb::Found { serial: None, ..one_s(7) });
    read.probe.info.as_mut().unwrap()[6..].copy_from_slice(&0x02eau16.to_le_bytes());
    read.probe.stages.truncate(1);
    let (parts, replacement) = read.checked(&original, &stages()[..1]).unwrap();
    assert_eq!(parts, [(2, (5, 23, 6))]);
    assert_eq!(original.bcd, replacement.bcd);
    assert!(Confirmation::issue(&original, &replacement, parts[0].1).is_none());
    assert!(check_series_options(&original, (3, 1, 1221), false, false, false, false).is_err());
    // Even a successful read-only return on the same port cannot authorize the replacement.
    assert!(check_write_return(&original, &replacement).is_err());
    assert!(check_series_options(&original, (3, 1, 1221), false, false, true, false).is_ok());
}

#[test]
fn confirmed_device_cannot_be_reselected_after_the_dialog() {
    let original = one_s(5);
    let returned = one_s(7);
    let source = (5, 23, 6);
    let proof = Confirmation::issue(&original, &returned, source).unwrap();
    let fresh = Confirmation::issue(&original, &returned, source).unwrap();
    assert!(proof[..32] != fresh[..32] && proof[32..] != fresh[32..]);
    assert!(!proof.contains(original.serial.as_deref().unwrap()));
    let args = ["fw", "--expect", "3.1.1221", "--confirmed-device", "1:7:02ea:5.23.6:stdin-v1"];
    let c = crate::parse_flash_with_input(&args, proof.as_bytes()).unwrap().confirmation.unwrap();
    assert!(c.matches(&returned));
    assert!(!c.matches(&original));
    assert!(!c.matches(&controller(7)));
    assert!(check_write_return(&returned, &one_s(11)).is_ok());
    for replacement in [
        usb::Found { serial: Some("test-b".into()), ..one_s(7) },
        usb::Found { serial: None, ..one_s(7) },
        usb::Found { ports: vec![2, 1], ..one_s(7) },
        usb::Found { bus: 2, ..one_s(7) },
    ] {
        assert!(!c.matches(&replacement));
        assert!(check_write_return(&returned, &replacement).is_err());
        assert!(Confirmation::issue(&original, &replacement, source).is_none());
    }
    assert!(Confirmation::issue(&controller(5), &controller(7), source).is_none());
    assert!(Confirmation::issue(&original, &returned, (5, 24, 6)).is_none());
    for field in ["1:8:02ea:5.23.6:stdin-v1", "2:7:02ea:5.23.6:stdin-v1", "1:7:02ea:3.1.1221:stdin-v1"] {
        let mut changed = args;
        changed[4] = field;
        let c = crate::parse_flash_with_input(&changed, proof.as_bytes()).unwrap().confirmation.unwrap();
        assert!(!c.matches(&returned));
    }
    assert!(Confirmation::from_input(1, 7, 0x02ea, (5, 23, 7), proof.as_bytes()).is_err());
    let mixed = format!("{}{}", &proof[..32], &fresh[32..]);
    let c = crate::parse_flash_with_input(&args, mixed.as_bytes()).unwrap().confirmation.unwrap();
    assert!(!c.matches(&returned));
}

#[test]
fn check_series_commits_requires_three_ordered_acknowledgments_on_their_own_handles() {
    use proto::Op::{Begin, Commit, Reset};
    let begin = |stage| Begin { stage, addr: 0, len: 0, ver: (5, 23, 6) };
    let logs = |order: &[u32]| order.iter().map(|&s| vec![begin(s), Commit, Reset(7)]).collect::<Vec<_>>();
    let mut good = logs(&[4, 3, 2]);
    good.insert(0, vec![begin(4), Reset(7)]); // restart, not a commit
    good.push(vec![proto::Op::Query(2), Reset(7)]);
    assert!(check_series_commits(&good).is_ok());
    for order in [&[][..], &[4, 3], &[2, 4, 3], &[4, 2, 3], &[4, 4, 2], &[4, 3, 2, 2]] {
        assert!(check_series_commits(&logs(order)).is_err());
    }
    for invalid in [vec![Commit], vec![begin(4), Reset(7), Commit], vec![begin(4), Commit, Commit]] {
        let mut bad = good.clone();
        bad[1] = invalid;
        assert!(check_series_commits(&bad).is_err());
    }
}

#[test]
fn contradictory_usb_and_series_main_versions_are_not_approved() {
    let old = [(2, (5, 9, 2709)), (4, (5, 9, 328)), (3, (5, 9, 2709))];
    assert!(check_descriptor(&controller(7), &old).is_err());
    let older = usb::Found { bcd: 0x0509, ..controller(7) };
    assert!(check_descriptor(&older, &old).is_ok());
    assert!(readback().checked(&older, &stages()).is_err());
    assert!(check_descriptor(&usb::Found { bcd: 0x0518, ..controller(7) }, &old).is_err());
}

#[test]
fn one_s_preflight_checks_main_even_when_it_is_last_in_manifest_order() {
    let pad = usb::Found { pid: 0x02ea, bcd: 0x0301, ..controller(7) };
    let parts = [(4, (3, 1, 152)), (3, (3, 1, 1221)), (2, (3, 1, 1221))];
    assert!(check_descriptor(&pad, &parts).is_ok());
    assert!(check_descriptor(&pad, &parts[..2]).is_err());
    assert!(check_descriptor(&usb::Found { bcd: 0x0517, ..pad }, &parts).is_err());
}

#[test]
fn simultaneous_query_and_restoration_failures_are_both_reported() {
    let mut read = readback();
    read.probe.error = Some("query failed".into());
    read.returned = Err("no input".into());
    let e = read.checked(&controller(5), &stages()).err().unwrap();
    assert!(e.contains("query failed") && e.contains("no input"));
}

#[test]
fn readback_checked_preserves_plan_order_and_the_returned_address() {
    let d = controller(5);
    let (parts, returned) = readback().checked(&d, &stages()).unwrap();
    assert_eq!(parts, [(2, (5, 23, 6)), (4, (5, 23, 330)), (3, (5, 23, 6))]);
    assert_eq!(returned.address, 7);
    let mut wrong_model = readback();
    wrong_model.probe.info.as_mut().unwrap()[6] = 0xea;
    let mut reordered = readback();
    reordered.probe.stages.swap(1, 2);
    let mut missing = readback();
    missing.probe.stages.pop();
    let mut undecodable = readback();
    undecodable.probe.stages[1].ver = None;
    for invalid in [wrong_model, reordered, missing, undecodable] {
        assert!(invalid.checked(&d, &stages()).is_err());
    }
}

#[test]
fn verify_readback_checks_each_build_even_when_usb_major_minor_match() {
    let d = controller(5);
    assert!(readback().restored());
    assert!(verify_readback(&d, &stages(), "5.23", readback()).is_ok());
    assert!(verify_readback(&d, &stages(), "5.9", readback()).is_err());
    let mut stale_four = readback();
    stale_four.probe.stages[1].ver = Some((5, 9, 328));
    let (stage, msg) = verify_readback(&d, &stages(), "5.23", stale_four).unwrap_err();
    assert_eq!(stage, Some(4));
    assert!(msg.contains("5.9.328") && msg.contains("5.23.330"));
    for (i, s) in stages().iter().enumerate() {
        let mut read = readback();
        read.probe.stages[i].ver = Some((5, 23, s.ver.2 - 1));
        let (stage, msg) = verify_readback(&d, &stages(), "5.23", read).unwrap_err();
        assert_eq!(stage, Some(s.stage));
        assert!(msg.contains(&v3(s.ver)));
    }
}

#[test]
fn verification_open_failure_keeps_the_observed_descriptor_mismatch() {
    let (_, detail) = verification_open_error("5.9", "5.23", "cannot claim".into());
    assert!(detail.contains("5.9 over USB") && detail.contains("expected 5.23") && detail.contains("cannot claim"));
    assert_eq!(verification_open_error("5.23", "5.23", "cannot claim".into()), (None, "cannot claim".into()));
}

#[test]
fn verify_readback_keeps_all_wrong_builds_and_usb_and_restoration_errors() {
    let mut read = readback();
    read.probe.stages[1].ver = Some((5, 23, 329));
    read.probe.stages[2].ver = Some((5, 23, 5));
    read.returned = Err("missing input".into());
    let (stage, error) = verify_readback(&controller(5), &stages(), "5.9", read).unwrap_err();
    assert_eq!(stage, Some(4));
    for detail in ["stage 4 reported 5.23.329", "expected 5.23.330", "stage 3 reported 5.23.5", "expected 5.23.6", "over USB", "missing input"] {
        assert!(error.contains(detail), "{error}");
    }
}

#[test]
fn verify_readback_requires_both_successful_queries_and_input_restoration() {
    let d = controller(5);
    let mut failed_query = readback();
    failed_query.probe.error = Some("query failed".into());
    let mut no_input = readback();
    no_input.returned = Err("input missing".into());
    assert!(failed_query.restored());
    assert!(!no_input.restored());
    for (read, expected) in [(failed_query, "query failed"), (no_input, "input missing")] {
        let (_, msg) = verify_readback(&d, &stages(), "5.23", read).unwrap_err();
        assert!(msg.contains(expected));
    }
}

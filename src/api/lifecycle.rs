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
    for field in ["1:8:02ea:5.23.6:stdin-v1", "2:7:02ea:5.23.6:stdin-v1", "1:7:02ea:5.23.7:stdin-v1"] {
        let mut changed = args;
        changed[4] = field;
        let c = crate::parse_flash_with_input(&changed, proof.as_bytes()).unwrap().confirmation.unwrap();
        assert!(!c.matches(&returned));
    }
    let mixed = format!("{}{}", &proof[..32], &fresh[32..]);
    let c = crate::parse_flash_with_input(&args, mixed.as_bytes()).unwrap().confirmation.unwrap();
    assert!(!c.matches(&returned));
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

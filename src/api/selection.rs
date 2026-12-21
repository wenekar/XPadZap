//! Exact checks bind the initial enumeration before handing it to read_current.
use super::*;

fn one_s(address: u8) -> usb::Found {
    usb::Found { bus: 1, ports: vec![2], address, vid: 0x045e, pid: 0x02ea, bcd: 0x0301,
        product: None, readable: true, serial: Some("test-one".into()) }
}

fn selected() -> DeviceSelection { DeviceSelection::parse("1:5:045e:02ea:3.1").unwrap() }

fn report() -> Readback {
    let stages = [(2, 1221), (4, 152), (3, 1221)].into_iter().map(|(stage, build)| proto::ProbeStage {
        stage, raw: vec![], ver: Some((3, 1, build)), expected: (3, 1, 0),
    }).collect();
    Readback {
        probe: proto::ProbeResult { info: Some(vec![0, 0, 2, 0, 0x5e, 4, 0xea, 2]), stages, error: None },
        reset: Ok(()), returned: Ok(one_s(7)),
    }
}

// Zero-filled test images, including a different payload with the exact 5.23.6 layout.
fn cret_image(minor: u16, parts: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut offset = 0x40 * (1 + parts.len());
    let mut data = vec![0; offset + parts.iter().map(|p| p.2 as usize).sum::<usize>()];
    data[..4].copy_from_slice(b"rdhm");
    data[4] = 1;
    data[8..10].copy_from_slice(&0x045eu16.to_le_bytes());
    data[10..12].copy_from_slice(&0x02eau16.to_le_bytes());
    data[12] = 5;
    data[14..16].copy_from_slice(&minor.to_le_bytes());
    data[16] = 6;
    data[0x1c] = parts.len() as u8;
    for (i, &(stage, addr, len)) in parts.iter().enumerate() {
        let start = (i + 1) * 0x40;
        let build = if stage == 4 { 330 } else { 6 };
        for (j, value) in [stage, 0, offset as u32, len, addr, len, 5 | (minor as u32) << 16, build].iter().enumerate() {
            let pos = start + j * 4;
            data[pos..pos + 4].copy_from_slice(&value.to_le_bytes());
        }
        offset += len as usize;
    }
    data
}

#[test]
fn catalogue_cret_downloads_do_not_enrol_plans_for_manual_or_resetting_preflight() {
    let main = (2, 0x1000_5000, 0x22000);
    let four = (4, 0x1002_7000, 0x7e000);
    let three = (3, 0x1002_7000, 0x7e000);
    for (minor, parts, digest) in [
        (23, &[four, main][..], "61L0ki7-B1lo4chuVMBi9a8Z_63_Sbag_v1Qr1Nrua4="),
        (23, &[(4, 0x1002_7000, 4096), (3, 0x1002_8000, 4096), main], "igW02iovuu-OKZKJ2uAxM0VrSOEoS9nlle01WJVsGN4="),
        (24, &[four, three, main], "8r3jk1BrWqVHpo4V2Kb1TqO-rY5BaIgdKm6NV8vYSDI="),
        (23, &[four, three, main], "aBVMjIDdJ_GhUh9uMgAy7OWe0v0PM28-zLKwK1ZlgCY="),
    ] {
        let data = cret_image(minor, parts);
        let name = format!("CRET_045E_02EA_v_5_{minor}_6_0_h_{digest}.bin");
        let cat = catalogue::parse(&json!({"p":known::BASE, "d":[{"__n":"cret", "id":"045E_02EA", "f":[{"p":name}]}]}).to_string()).unwrap();
        assert!(eligible_image(&name, &data, Some(&cat)).is_ok());
        let plan = proto::plan(&data).unwrap();
        assert_eq!(proto::known_one_s_target(&plan).is_some(), minor == 23 && parts == [four, three, main]);
        assert!(eligible_plan(&name, &data, Some(&cat)).err().unwrap().contains("offline inspection only"));
        let manual = inspect_manual(&name, &data, &[one_s(5)], Some(&cat));
        assert!(manual["ok"] == false && manual["stages"] == json!([]));
        let pinned = known::model_for_pid(0x02ea).unwrap().fws[0].file;
        assert!(eligible_plan(pinned, &data, Some(&cat)).err().unwrap().contains("checksum"));
    }
}

#[test]
#[ignore = "requires CRET 3.1.1221 and 5.23.6 in XPADZAP_FW_DIR"]
fn both_builtin_one_s_files_report_only_the_checked_writable_plan() {
    let dir = std::env::var_os("XPADZAP_FW_DIR").unwrap();
    let model = known::model_for_pid(0x02ea).unwrap();
    assert_eq!(model.fws.len(), 2);
    for f in model.fws {
        let data = std::fs::read(std::path::Path::new(&dir).join(f.file)).unwrap();
        let (img, plan) = eligible_plan(f.file, &data, None).unwrap();
        let target = (img.major, img.minor, img.build);
        assert_eq!(proto::known_one_s_target(&plan), Some(target));
        let manual = inspect_manual(f.file, &data, &[one_s(5)], None);
        assert!(manual["ok"] == true && manual["version"] == v3(target) && manual["device"] == "045e:02ea");
        assert_eq!(manual["stages"], json!(plan.iter().map(|s| json!({"stage":s.stage, "addr":format!("0x{:08x}", s.addr),
            "bytes":s.len, "version":v3(s.ver)})).collect::<Vec<_>>()));
        assert_eq!(inspect_manual(f.file, &data, &[], None)["ok"], false);
    }
}

#[test]
#[ignore = "requires MERL 5.23.6 in XPADZAP_FW_DIR"]
fn inspect_manual_merl_reports_only_writable_stages_in_manifest_order() {
    let dir = std::env::var_os("XPADZAP_FW_DIR").unwrap();
    let device = usb::Found { pid: 0x0b12, bcd: 0x0509, ..one_s(5) };
    let file = known::model_for_pid(device.pid).unwrap().fws[0].file;
    let data = std::fs::read(std::path::Path::new(&dir).join(file)).unwrap();
    let result = inspect_manual(file, &data, &[device], None);
    assert!(result["ok"] == true && result["device"] == "045e:0b12" && result["version"] == "5.23.6");
    assert_eq!(result["stages"], json!([
        {"stage":2,"addr":"0x10005000","bytes":0x22000,"version":"5.23.6"},
        {"stage":4,"addr":"0x10027000","bytes":0x7e000,"version":"5.23.330"},
        {"stage":3,"addr":"0x10027000","bytes":0x7e000,"version":"5.23.6"}
    ]));
    assert_eq!(inspect_manual(file, &data, &[one_s(5)], None)["ok"], false);
}

#[test]
fn device_selection_requires_canonical_status_fields() {
    assert!(selected().matches(&one_s(5)));
    assert!(DeviceSelection::parse("255:127:045e:0b12:5.23").is_some());
    for invalid in [
        "", "1:5:045e:02ea", "1:5:045e:02ea:3.1:", "0:5:045e:02ea:3.1", "256:5:045e:02ea:3.1",
        "1:0:045e:02ea:3.1", "1:128:045e:02ea:3.1", "+1:5:045e:02ea:3.1", "1:05:045e:02ea:3.1",
        "1:5:145e:02ea:3.1", "1:5:045e:0000:3.1", "1:5:045e:2ea:3.1", "1:5:045e:02EA:3.1",
        "1:5:045e:02ea:03.1", "1:5:045e:02ea:3.1.0", "1:5:045e:02ea:3.256", "1:5:045e:02ea:3.1\n",
    ] {
        assert!(DeviceSelection::parse(invalid).is_none(), "{invalid}");
    }
}

#[test]
fn version_result_refuses_swaps_before_claim_even_for_diagnostic_checks() {
    for devs in [
        vec![], vec![one_s(5), one_s(7)], vec![one_s(6)],
        vec![usb::Found { bus: 2, ..one_s(5) }], vec![usb::Found { bcd: 0x0517, ..one_s(5) }],
        vec![usb::Found { vid: 0x1234, ..one_s(5) }], vec![usb::Found { pid: 0x0b12, ..one_s(5) }],
    ] {
        for confirm in [false, true] {
            let result = version_result(&devs, Some(selected()), confirm, |_, _| panic!("read after selection changed"));
            assert!(result["ok"] == false && result.get("identity").is_none());
        }
    }
    let result = version_result(&[one_s(5)], None, true, |_, _| panic!("unbound confirmation"));
    assert!(result["ok"] == false);
}

#[test]
fn version_result_checks_all_parts_and_binds_confirmation_only_to_the_returned_address() {
    for (selection, confirm) in [(None, false), (Some(selected()), false), (Some(selected()), true)] {
        let result = version_result(&[one_s(5)], selection, confirm, |d, plan| {
            assert_eq!(d.address, 5);
            assert_eq!(plan.iter().map(|s| s.stage).collect::<Vec<_>>(), [2, 4, 3]);
            Ok(report())
        });
        assert!(result["ok"] == true && result["unfinished"] == false && result["address"] == 7);
        assert!(result["parts"][1]["version"] == "3.1.152");
        if confirm && cfg!(feature = "flash") {
            let proof = result["identity"].as_str().unwrap();
            let confirmation = Confirmation::from_input(1, 7, 0x02ea, (3, 1, 1221), proof.as_bytes()).unwrap();
            assert!(confirmation.matches(&one_s(7)) && !confirmation.matches(&one_s(5)));
        } else {
            assert!(result.get("identity").is_none());
        }
    }
    let original = usb::Found { serial: None, ..one_s(5) };
    let result = version_result(&[original], Some(selected()), true, |_, _| {
        Ok(Readback { returned: Ok(usb::Found { serial: None, ..one_s(7) }), ..report() })
    });
    assert!(result["ok"] == true && result["restored"] == true && result.get("identity").is_none());
}

#[test]
fn version_result_never_confirms_mixed_partial_or_failed_one_s_reports() {
    for (index, wrong) in [(2, (0, 0, 0)), (2, (5, 23, 6)), (1, (3, 1, 153)), (0, (3, 1, 1220))] {
        let mut read = report();
        read.probe.stages[index].ver = Some(wrong);
        let result = version_result(&[one_s(5)], Some(selected()), true, |_, _| Ok(read));
        assert!(result["unfinished"] == true && result.get("identity").is_none());
    }
    let mut missing = report();
    missing.probe.stages.pop();
    let mut failed = report();
    failed.probe.error = Some("query failed".into());
    for (read, reason) in [(missing, "only some"), (failed, "query failed")] {
        let result = version_result(&[one_s(5)], Some(selected()), true, |_, _| Ok(read));
        assert!(result["ok"] == false && result["restored"] == true && result.get("identity").is_none());
        assert!(result["error"].as_str().unwrap().contains(reason));
    }
}

//! Feed the real Series simulator's progress through the same JSON formatters
//! used by the CLI. No USB, journal, GUI proof, trace or firmware bytes in output.
use super::*;
use crate::api::progress;
use serde_json::json;

#[test]
#[ignore = "requires private MERL 5.23.6 image; see tests/check_series_stream.py"]
fn series_gui_stream() {
    let _g = guard();
    let model = crate::known::model_for_pid(0x0b12).unwrap();
    let name = model.fws[0].file;
    let dir = std::env::var_os("XPADZAP_FW_DIR").unwrap();
    let data = std::fs::read(std::path::Path::new(&dir).join(name)).unwrap();
    let stages = plan(&data).unwrap();
    for restart in [false, true] {
        let pad = Pad::new(&stages);
        pad.scenario.borrow_mut().restart_four = restart;
        pad.scenario.borrow_mut().zero_on_four_restart = restart;
        let events = RefCell::new(vec![progress::plan(model, name, &data, &stages, "5.9.2709", "5.23.6", "upgrade", false)]);
        let logs = run_update_approved(|n| {
            if n > 0 { events.borrow_mut().push(progress::waiting()); }
            events.borrow_mut().push(progress::session(n));
            Ok(pad.open())
        }, &stages, ID, &START, &mut |e| events.borrow_mut().push(progress::event(&stages, e))).unwrap();
        pad.check_complete();
        let mut wire = pad.open();
        let (probe, reset) = probe_with_layout(&mut wire, &stages, true, ID, &mut |_| {}, Some(true)).unwrap();
        assert!(reset.is_ok() && probe.error.is_none());
        assert!(probe.stages.iter().map(|s| s.ver.unwrap()).eq(FINISH));
        let parts = probe.stages.iter().map(|s| {
            let (a, b, c) = s.ver.unwrap();
            json!({"stage":s.stage, "version":format!("{a}.{b}.{c}")})
        }).collect();
        let mut events = events.into_inner();
        let totals = progress::Totals::from_logs(&logs);
        // The mock has no evdev; the separate lifecycle tests exercise restoration failures.
        events.push(totals.verify(stages.len(), &crate::usb::bcd_version(wire.usb_bcd().unwrap()), "5.23", parts, true, true));
        events.push(totals.success("5.23.6"));
        assert_eq!(events.last().unwrap()["commits_acknowledged"], 3);
        assert_eq!(events.iter().filter(|e| e["event"] == "block").count(), 286);
        if std::env::var_os("XPADZAP_TEST_STREAM").is_some() {
            println!("XPADZAP_SIMULATED_STREAM {}", serde_json::to_string(&events).unwrap());
        }
    }
}

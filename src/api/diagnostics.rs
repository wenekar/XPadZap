//! Exercise claim → query → reset → release → input with a send-driven fake.
//! Signals and the sticky process-wide stop flag are confined to fresh test processes.
use super::*;
use crate::tests::isolated;
use std::{cell::RefCell, collections::VecDeque, time::Duration};

fn controller(address: u8) -> usb::Found {
    usb::Found { bus: 1, ports: vec![2], address, vid: 0x045e, pid: 0x02ea, bcd: 0x0517,
        product: None, readable: true, serial: None }
}

fn stages() -> Vec<proto::PlanStage<'static>> {
    [4, 2].into_iter().map(|stage| proto::PlanStage {
        stage, addr: 0, len: 0, ver: (5, 23, 6), data: &[],
    }).collect()
}

#[derive(Clone, Copy, Default)]
enum Reply { #[default] Valid, ShortInfo, WrongModel, ShortStage, QueryFailure, WrongBuild, WrongMain, BeginFailure, Series { old_size: bool } }

#[derive(Default)]
struct Fixture {
    signal: Option<(&'static str, i32)>,
    reply: Reply,
    fail_reset: bool,
    fail_input: bool,
    events: RefCell<Vec<&'static str>>,
}

impl Fixture {
    fn record(&self, event: &'static str) {
        self.events.borrow_mut().push(event);
        if let Some((at, sig)) = self.signal {
            if event == at { assert_eq!(unsafe { libc::raise(sig) }, 0); }
        }
    }

    fn claim(&self, defer_stop: bool) -> Result<Wire<'_>, String> {
        assert!(!defer_stop);
        if matches!(self.signal, Some(("serial", _))) { self.record("serial"); }
        link::claim_if_running(defer_stop, || {
            self.record("claim");
            Ok(Wire { fixture: self, incoming: VecDeque::from([vec![2]]), seq: 0 })
        })
    }

    fn wait(&self, d: &usb::Found, timeout: Duration, require_input: bool) -> Result<usb::Found, String> {
        assert_eq!((d.address, timeout, require_input), (5, Duration::from_secs(10), true));
        self.record("input");
        if self.fail_input { return Err("missing input".into()); }
        Ok(controller(7))
    }

    fn collect(&self) -> Result<Readback, String> {
        read_current_with(&controller(5), &stages(), |d, defer_stop| {
            assert_eq!(d.address, 5);
            self.claim(defer_stop)
        }, |d, t, input, gone| { assert!(!gone); self.wait(d, t, input) })
    }

    fn read(&self) -> Result<Readback, String> { self.collect()?.confirm_reset() }

    fn update(&self) -> String {
        let mut plan = stages();
        plan[0].ver.2 += 1;
        self.update_with(&plan)
    }

    fn update_with(&self, plan: &[proto::PlanStage]) -> String {
        install_stop_handlers().unwrap();
        proto::run_synthetic_update(self, plan, (0x045e, 0x02ea), &[(5, 23, 6); 2], &mut |event| {
            if let proto::Event::Info(_) = event { self.record("before begin"); }
        }).unwrap_err()
    }
}

impl<'a> proto::UpdateConnections<Wire<'a>> for &'a Fixture {
    fn open(&mut self, n: usize, defer_stop: bool) -> Result<Wire<'a>, String> {
        assert_eq!(n, 0, "no reopening");
        self.claim(defer_stop)
    }

    fn wait_input(&mut self) -> Result<(), String> {
        wait_input(&controller(5), false, |d, t, input, _| self.wait(d, t, input)).map(|_| ())
    }
}

struct Wire<'a> {
    fixture: &'a Fixture,
    incoming: VecDeque<Vec<u8>>,
    seq: u8,
}

impl Drop for Wire<'_> {
    fn drop(&mut self) { self.fixture.record("release"); }
}

impl proto::Link for Wire<'_> {
    fn usb_bcd(&self) -> Option<u16> { Some(0x0517) }

    fn send(&mut self, p: &[u8]) -> Result<(), String> {
        let payload = match (p[0], p[4]) {
            (5, 7) => {
                self.fixture.record("reset");
                return if self.fixture.fail_reset { Err("reset send error".into()) } else { Ok(()) };
            }
            (1, _) if matches!(self.fixture.reply, Reply::WrongModel) => {
                self.fixture.record("wrong model ACK");
                return Err("host ACK failed".into());
            }
            (5, 0) | (0x0a, _) | (1, _) => return Ok(()),
            (0x0c, 0) => {
                self.fixture.record("info");
                match self.fixture.reply {
                    Reply::ShortInfo => vec![0, 0],
                    Reply::Series { .. } => {
                        let mut info = vec![0, 0, 2, 0, 0x5e, 4, 0x12, 0x0b, 0, 16, 0, 0];
                        info.resize(60, 0);
                        info
                    },
                    Reply::WrongModel => vec![0, 0, 2, 0, 0x5e, 4, 0x12, 0x0b],
                    _ => vec![0, 0, 2, 0, 0x5e, 4, 0xea, 2],
                }
            }
            (0x0c, 1) => {
                let mut r = vec![1, 0, p[5], 0, 0, 0, 5, 0, 23, 0, 6, 0, 0, 0];
                if let Reply::Series { old_size } = self.fixture.reply {
                    if p[5] == 4 { r[10..14].copy_from_slice(&330u32.to_le_bytes()); }
                    if p[5] == 2 && old_size {
                        r[8] = 9;
                        r[10..14].copy_from_slice(&2709u32.to_le_bytes());
                    }
                    let layout: Option<(u32, u32)> = match p[5] {
                        1 => Some((0x1000_0000, 0x5000)),
                        2 => Some((0x1000_5000, if old_size { 0x21000 } else { 0x22000 })),
                        3 | 4 => Some((0x1002_7000, 0x7e000)),
                        5..=7 => None,
                        _ => panic!("unexpected partition"),
                    };
                    if let Some((start, len)) = layout {
                        for value in [0x1a25_3a45, start, len] { r.extend(value.to_le_bytes()); }
                    } else {
                        r = vec![1, 2, p[5], 0, 0, 0];
                    }
                }
                if matches!(self.fixture.reply, Reply::ShortStage) { r.pop(); }
                if matches!(self.fixture.reply, Reply::WrongBuild) && p[5] == 4 { r[10] = 7; }
                if matches!(self.fixture.reply, Reply::WrongMain) && p[5] == 2 { r[8] = 9; }
                r
            }
            (0x0c, 2) if matches!(self.fixture.reply, Reply::BeginFailure) => {
                self.fixture.record("begin");
                return Err("uncertain begin send".into());
            }
            _ => panic!("no BEGIN or other write command is allowed"),
        };
        self.incoming.push_back(vec![1, 0x20, p[2], 9, 0, 0x0c, 0x20, p[3], 0, 0, 0, 0, 0]);
        self.seq += 1;
        let mut frame = vec![0x0c, 0x30, self.seq, payload.len() as u8];
        frame.extend(payload);
        self.incoming.push_back(frame);
        Ok(())
    }

    fn recv(&mut self, _: Duration) -> Result<Option<Vec<u8>>, String> {
        let Some(p) = self.incoming.pop_front() else { return Ok(None) };
        if p[0] == 0x0c && p[4] == 1 {
            self.fixture.record(if p[6] == 4 { "query" } else { "last query" });
            if matches!(self.fixture.reply, Reply::QueryFailure) { return Err("query read error".into()); }
        }
        Ok(Some(p))
    }
}

#[test]
fn read_current_defers_termination_through_one_same_handle_reset_and_input_wait() {
    isolated(&["claim", "query", "last query", "reset", "release", "input"], |at| {
        let signal = match at {
            "claim" => ("claim", libc::SIGTERM),
            "query" => ("query", libc::SIGINT),
            "last query" => ("last query", libc::SIGHUP),
            "reset" => ("reset", libc::SIGTERM),
            "release" => ("release", libc::SIGHUP),
            "input" => ("input", libc::SIGINT),
            _ => unreachable!(),
        };
        let f = Fixture { signal: Some(signal), ..Default::default() };
        let read = f.read().unwrap();
        assert!(read.restored());
        let error = read.checked(&controller(5), &stages()).err().unwrap();
        assert!(error.contains("stopped") && error.contains("input returned"), "{error}");
        let mut expected = vec!["claim"];
        if at != "claim" { expected.extend(["info", "query"]); }
        if !matches!(at, "claim" | "query") { expected.push("last query"); }
        expected.extend(["reset", "release", "input"]);
        assert!(stop_requested());
        assert!(f.read().is_err(), "a pending stop cannot authorize another claim");
        assert_eq!(*f.events.borrow(), expected);
    });
}

#[test]
fn read_current_does_not_lose_a_stop_pending_before_installation() {
    isolated(&["blocked", "already requested"], |case| {
        if case == "blocked" {
            unsafe {
                let mut set = std::mem::zeroed();
                assert_eq!(libc::sigemptyset(&mut set), 0);
                assert_eq!(libc::sigaddset(&mut set, libc::SIGTERM), 0);
                assert_eq!(libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()), 0);
                assert_eq!(libc::raise(libc::SIGTERM), 0);
            }
        } else {
            proto::STOP.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let f = Fixture::default();
        assert!(f.read().err().unwrap().contains("stopped"));
        assert!(stop_requested() && f.events.borrow().is_empty());
    });
}

#[test]
fn stop_during_serial_read_prevents_diagnostic_and_first_update_claim() {
    isolated(&["read", "write"], |case| {
        let f = Fixture { signal: Some(("serial", libc::SIGTERM)), ..Default::default() };
        let error = if case == "read" { f.read().err().unwrap() } else {
            let error = f.update();
            assert_eq!(proto::last_fault().unwrap().code, "stopped");
            error
        };
        assert_eq!(error, proto::STOP_BEFORE_CLAIM);
        assert!(stop_requested());
        assert_eq!(*f.events.borrow(), ["serial"]);
    });
}

#[test]
fn first_checked_session_stop_resets_once_before_release_and_input_observation() {
    const STOPS: &[&str] = &["claim", "info", "query", "last query", "before begin"];
    isolated(STOPS, |case| {
        let at = STOPS.iter().copied().find(|s| *s == case).unwrap();
        let f = Fixture { signal: Some((at, libc::SIGTERM)), ..Default::default() };
        let error = f.update();
        let fault = proto::last_fault().unwrap();
        assert_eq!((fault.code, fault.state), ("stopped", proto::State::Untouched));
        assert_eq!(fault.detail, error);
        assert!(error.contains("gamepad input returned"));
        let timeline = ["claim", "info", "query", "last query", "last query", "query", "before begin"];
        let mut expected = timeline[..=timeline.iter().position(|&event| event == at).unwrap()].to_vec();
        expected.extend(["reset", "release", "input"]);
        assert_eq!(*f.events.borrow(), expected);
    });
}

#[test]
fn stop_during_no_op_reset_observes_input_without_sending_another_reset() {
    isolated(&["sent", "uncertain"], |case| {
        let f = Fixture { signal: Some(("reset", libc::SIGINT)), fail_reset: case == "uncertain", ..Default::default() };
        let error = f.update_with(&stages());
        let fault = proto::last_fault().unwrap();
        assert_eq!(fault.detail, error);
        assert_eq!(fault.code, if f.fail_reset { "link-error" } else { "stopped" });
        assert_eq!(error.contains("reset send error"), f.fail_reset);
        assert_eq!(error.contains("reset was not confirmed"), f.fail_reset);
        assert_eq!(*f.events.borrow(), ["claim", "info", "query", "last query", "reset", "release", "input"]);
    });
}

#[test]
fn first_checked_session_stop_keeps_query_and_cleanup_failures() {
    isolated(&["input", "reset", "both"], |case| {
        let f = Fixture { signal: Some(("query", libc::SIGINT)), reply: Reply::QueryFailure,
            fail_reset: case != "input", fail_input: case != "reset", ..Default::default() };
        let error = f.update();
        let fault = proto::last_fault().unwrap();
        assert_eq!((fault.code, fault.state, fault.stage), ("link-error", proto::State::Untouched, Some(4)));
        assert_eq!(fault.detail, error);
        assert!(stop_requested() && error.contains("query read error"));
        assert_eq!(error.contains("reset send error"), f.fail_reset);
        assert_eq!(error.contains("missing input"), f.fail_input);
        assert_eq!(error.contains("reset was not confirmed"), !f.fail_input);
        assert_eq!(*f.events.borrow(), ["claim", "info", "query", "reset", "release", "input"]);
    });
}

#[test]
fn concurrent_stop_preserves_first_wrong_build_before_cleanup() {
    isolated(&["wrong build"], |_| {
        let f = Fixture { reply: Reply::WrongBuild, signal: Some(("query", libc::SIGTERM)), ..Default::default() };
        let error = f.update();
        let fault = proto::last_fault().unwrap();
        assert_eq!((fault.code, fault.stage, fault.state), ("inconsistent-stages", Some(4), proto::State::Untouched));
        assert!(stop_requested() && error.contains("changed since preflight") && error.contains("gamepad input returned"));
        assert_eq!(fault.detail, error);
        assert_eq!(*f.events.borrow(), ["claim", "info", "query", "reset", "release", "input"]);
    });
}

#[test]
fn stop_during_restoration_keeps_a_completed_descriptor_contradiction() {
    isolated(&["wrong main"], |_| {
        let f = Fixture { reply: Reply::WrongMain, signal: Some(("input", libc::SIGTERM)), ..Default::default() };
        let error = f.read().unwrap().checked(&controller(5), &stages()).err().unwrap();
        assert!(error.contains("stopped") && error.contains("contradicts stage 2"), "{error}");
    });
}

#[test]
fn diagnostic_identity_refusal_releases_without_reset_even_if_stopped() {
    isolated(&["ordinary", "stopped"], |case| {
        let signal = (case == "stopped").then_some(("info", libc::SIGTERM));
        let f = Fixture { reply: Reply::WrongModel, signal, ..Default::default() };
        let error = f.read().err().unwrap();
        assert!(error.contains("found as 045e:02ea") && error.contains("input restoration unconfirmed"));
        assert_eq!(stop_requested(), signal.is_some());
        assert_eq!(*f.events.borrow(), ["claim", "info", "release"]);
    });
}

#[test]
fn first_checked_session_never_resets_on_identity_refusal_or_uncertain_begin() {
    isolated(&["identity", "identity and stop", "begin"], |case| {
        if case != "begin" {
            let signal = (case == "identity and stop").then_some(("info", libc::SIGTERM));
            let f = Fixture { reply: Reply::WrongModel, signal, ..Default::default() };
            assert!(f.update().contains("found as 045e:02ea"));
            assert_eq!(proto::last_fault().unwrap().code, "identity-mismatch");
            assert_eq!(stop_requested(), signal.is_some());
            assert_eq!(*f.events.borrow(), ["claim", "info", "release"]);
        } else {
            let f = Fixture { signal: Some(("begin", libc::SIGHUP)), reply: Reply::BeginFailure, ..Default::default() };
            assert!(f.update().contains("uncertain begin send") && stop_requested());
            assert_eq!(proto::last_fault().unwrap().state, proto::State::StageBegun);
            assert_eq!(*f.events.borrow(), ["claim", "info", "query", "last query", "last query", "query", "before begin", "begin", "release"]);
        }
    });
}

#[test]
fn final_readback_requires_series_target_layout_and_identity_across_both_restarts() {
    isolated(&["final readback"], |_| {
        let series = |address| usb::Found { pid: 0x0b12, serial: Some("test".into()), ..controller(address) };
        let original = usb::Found { bcd: 0x0509, ..series(3) };
        let after = series(5);
        let plan: Vec<_> = [(2, 6), (4, 330), (3, 6)].into_iter().map(|(stage, build)| proto::PlanStage {
            stage, addr: 0, len: 0, ver: (5, 23, build), data: &[],
        }).collect();
        let f = Fixture { reply: Reply::Series { old_size: false }, ..Default::default() };
        let swapped = usb::Found { serial: Some("another".into()), ..series(5) };
        assert!(final_readback(&original, &swapped, &plan, |_, defer| f.claim(defer), |_, _, _, _| unreachable!()).is_err());
        assert!(f.events.borrow().is_empty());
        for (old_size, swapped) in [(false, false), (true, false), (false, true)] {
            let f = Fixture { reply: Reply::Series { old_size }, ..Default::default() };
            let read = final_readback(&original, &after, &plan, |_, defer| f.claim(defer), |d, t, input, gone| {
                assert!(!gone);
                f.wait(d, t, input)?;
                Ok(if swapped { usb::Found { ports: vec![3], ..series(7) } } else { series(7) })
            }).unwrap();
            assert_eq!(read.restored(), !swapped);
            assert!(f.events.borrow().ends_with(&["reset", "release", "input"]));
            let result = verify_readback(&after, &plan, "5.23", read);
            if old_size {
                let (stage, error) = result.unwrap_err();
                assert_eq!(stage, Some(2));
                assert!(error.contains("stage 2 reported 5.9.2709"));
                assert!(error.contains("stage 2 did not report the expected address and size"));
            } else if swapped {
                assert!(result.unwrap_err().1.contains("physical USB port changed"));
            } else {
                result.unwrap();
            }
        }
        // One S does not use the Series partition extension.
        let f = Fixture::default();
        let cret = |address| usb::Found { serial: Some("test".into()), ..controller(address) };
        let read = final_readback(&cret(3), &cret(5), &stages(), |_, defer| f.claim(defer), |_, _, _, _| Ok(cret(7))).unwrap();
        verify_readback(&cret(5), &stages(), "5.23", read).unwrap();
    });
}

#[test]
fn verify_readback_retains_wrong_build_even_if_reset_and_input_fail() {
    isolated(&["verification"], |_| {
        for (fail_reset, fail_input) in [(false, true), (true, false), (true, true)] {
            let f = Fixture { reply: Reply::WrongBuild, fail_reset, fail_input, ..Default::default() };
            let read = f.collect().unwrap();
            assert!(!read.restored());
            let (stage, error) = verify_readback(&controller(5), &stages(), "5.23", read).unwrap_err();
            assert_eq!(stage, Some(4));
            assert!(error.contains("stage 4 reported 5.23.7") && error.contains("expected 5.23.6"));
            assert_eq!(error.contains("reset send error"), fail_reset);
            assert_eq!(error.contains("missing input"), fail_input);
            assert_eq!(error.contains("reset was not confirmed"), !fail_input);
            assert_eq!(*f.events.borrow(), ["claim", "info", "query", "last query", "reset", "release", "input"]);
        }
        let f = Fixture { fail_reset: true, ..Default::default() };
        let read = f.collect().unwrap();
        assert!(!read.restored());
        let (stage, error) = verify_readback(&controller(5), &stages(), "5.23", read).unwrap_err();
        assert_eq!(stage, None);
        assert!(error.contains("reset was not confirmed"));
    });
}

#[test]
fn read_current_keeps_the_stop_handler_between_preflight_and_write() {
    isolated(&["after preflight"], |_| {
        let (parts, d) = Fixture::default().read().unwrap().checked(&controller(5), &stages()).unwrap();
        let versions: Vec<_> = parts.iter().map(|part| part.1).collect();
        assert_eq!(unsafe { libc::raise(libc::SIGHUP) }, 0);
        assert!(stop_requested());
        let result = proto::run_synthetic_update::<Wire>(|_| panic!("claimed after cancellation"),
            &stages(), (d.vid, d.pid), &versions, &mut |_| {});
        assert!(result.is_err());
    });
}

#[test]
fn read_current_interruption_does_not_replace_query_reset_or_input_failures() {
    isolated(&["interrupted read"], |_| {
        let f = Fixture { signal: Some(("query", libc::SIGTERM)), reply: Reply::QueryFailure,
            fail_reset: true, fail_input: true, ..Default::default() };
        let error = f.read().err().unwrap();
        assert!(stop_requested());
        for reason in ["query read error", "reset send error", "missing input"] {
            assert!(error.contains(reason), "{error}");
        }
        assert_eq!(*f.events.borrow(), ["claim", "info", "query", "reset", "release", "input"]);
    });
}

#[test]
fn read_current_preserves_bad_replies_and_query_errors_across_failed_cleanup() {
    isolated(&["failures"], |_| {
        for (reply, reason) in [
            (Reply::ShortInfo, "identity reply is too short"),
            (Reply::ShortStage, "malformed version reply for stage 4"), (Reply::QueryFailure, "query read error"),
        ] {
            for (fail_reset, fail_input) in [(false, true), (true, true), (true, false)] {
                let f = Fixture { reply, fail_reset, fail_input, ..Default::default() };
                let error = f.read().and_then(|r| r.checked(&controller(5), &stages())).err().unwrap();
                assert!(error.contains(reason), "{error}");
                assert_eq!(error.contains("reset send error"), fail_reset, "{error}");
                assert_eq!(error.contains("missing input"), fail_input, "{error}");
                if !fail_input { assert!(error.contains("reset was not confirmed"), "{error}"); }
                let mut expected = vec!["claim", "info"];
                if matches!(reply, Reply::ShortStage | Reply::QueryFailure) { expected.push("query"); }
                expected.extend(["reset", "release", "input"]);
                assert_eq!(*f.events.borrow(), expected);
            }
        }
    });
}

#[test]
fn verify_readback_does_not_lose_malformed_stage_when_input_is_missing() {
    isolated(&["readback"], |_| {
        let f = Fixture::default();
        let (parts, returned) = f.read().unwrap().checked(&controller(5), &stages()).unwrap();
        assert_eq!(parts, [(4, (5, 23, 6)), (2, (5, 23, 6))]);
        assert_eq!((returned.bus, returned.address), (1, 7));
        let mut read = Fixture { fail_input: true, ..Default::default() }.read().unwrap();
        read.probe.stages[0].ver = None;
        let (_, error) = verify_readback(&controller(5), &stages(), "5.23", read).unwrap_err();
        assert!(error.contains("part 4") && error.contains("missing input"), "{error}");
    });
}

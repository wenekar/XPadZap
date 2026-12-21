//! Model only the layout returned on 5.23. Stage 2 must not already be
//! enlarged before BEGIN, or still report the old size after its commit.
use super::*;

pub(super) fn extend_reply(p: &mut Vec<u8>) {
    let (base, len): (u32, u32) = match p[6] {
        1 => (0x1000_0000, 0x5000),
        2 => (0x1000_5000, if p[12] == 23 { 0x22000 } else { 0x21000 }),
        3 | 4 => (0x1002_7000, 0x7e000),
        5..=7 => {
            p[5] = 2;
            p[10..].fill(0);
            return;
        }
        _ => unreachable!(),
    };
    p[3] = 26;
    for word in [0x1a25_3a45u32, base, len] { p.extend_from_slice(&word.to_le_bytes()); }
}

struct Distorted<'a> {
    wire: Wire<'a>,
    fault: &'static str,
    main_reads: usize,
}

impl Link for Distorted<'_> {
    fn usb_bcd(&self) -> Option<u16> { self.wire.usb_bcd() }
    fn send(&mut self, p: &[u8]) -> Result<(), String> { self.wire.send(p) }
    fn recv(&mut self, t: Duration) -> Result<Option<Vec<u8>>, String> {
        let Some(mut p) = self.wire.recv(t)? else { return Ok(None); };
        if p.starts_with(&[12, 48]) {
            match (self.fault, p[4]) {
                ("protocol", 0) => p[6] = 1,
                ("short-info", 0) => p.truncate(63),
                ("small-write", 0) => p[13] = 8,
                (fault, 1) => {
                    if p[6] == 2 { self.main_reads += 1; }
                    match (fault, p[6]) {
                        ("short-old", 3) => p.truncate(17),
                        ("long-old", 4) => p.push(0),
                        ("early-layout", 2) => extend_reply(&mut p),
                        ("second-old", 2) if self.main_reads == 2 => p.push(0),
                        ("boot", 1) => p[27] += 16,
                        ("base", 2) => p[23] += 16,
                        ("main-size", 2) => p[27] ^= 0x30,
                        ("changed-layout", 2) if self.main_reads == 2 => p[27] ^= 0x30,
                        ("short", 2) => p.truncate(18),
                        ("magic", 2) => p[18] ^= 1,
                        ("overlap-three", 3) | ("overlap-four", 4) => p[23] -= 16,
                        ("fifth", 5) => p[5] = 0,
                        ("unknown-status", 6) => p[5] = 9,
                        ("wrong-id", 7) => p[6] = 5,
                        ("nonzero-tail", 7) => p[10] = 1,
                        _ => {}
                    }
                }
                _ => {}
            }
            p[3] = (p.len() - 4) as u8;
        }
        Ok(Some(p))
    }
}

#[test]
fn invalid_protocol_cannot_pass_preflight_or_any_install_session() {
    let _g = guard();
    let stages = fixtures();
    for fault in ["protocol", "short-info", "small-write"] {
        let pad = Pad::new(&stages);
        let mut link = Distorted { wire: pad.open(), fault, main_reads: 0 };
        let (read, reset) = probe_session_checked(&mut link, &stages, true, ID, &mut |_| {}).unwrap();
        assert!(reset.is_ok() && read.error.is_some());
        assert!(pad.scenario.borrow().attempts.is_empty());
        for at in 0..=3 {
            let pad = Pad::new(&stages);
            let result = run_update_approved(|n| Ok(Distorted {
                wire: pad.open(), fault: if n == at { fault } else { "ok" }, main_reads: 0,
            }), &stages, ID, &START, &mut |_| {});
            assert!(result.unwrap_err().contains("protocol 2"), "{fault} at {at}");
            assert_eq!(pad.scenario.borrow().attempts, [4, 3, 2][..at]);
            assert_eq!(pad.dev.borrow().resets as usize, at);
        }
    }
}

#[test]
fn old_versions_have_no_extension_even_on_the_return_from_four() {
    let _g = guard();
    let stages = fixtures();
    for fault in ["short-old", "long-old", "early-layout", "second-old"] {
        if fault != "second-old" {
            let pad = Pad::new(&stages);
            let mut link = Distorted { wire: pad.open(), fault, main_reads: 0 };
            let (read, reset) = probe_session_checked(&mut link, &stages, true, ID, &mut |_| {}).unwrap();
            assert!(reset.is_ok() && read.error.unwrap().contains("14-byte"));
            assert!(pad.scenario.borrow().attempts.is_empty());
        }
        for (at, restart) in [(0, false), (1, true), (1, false)] {
            let pad = Pad::new(&stages);
            pad.scenario.borrow_mut().restart_four = restart;
            pad.scenario.borrow_mut().zero_on_four_restart = restart;
            let result = run_update_approved(|n| Ok(Distorted {
                wire: pad.open(), fault: if n == at { fault } else { "ok" }, main_reads: 0,
            }), &stages, ID, &START, &mut |_| {});
            assert!(result.unwrap_err().contains("14-byte"), "{fault} at {at}");
            assert_eq!(last_fault().unwrap().code, "bad-reply");
            assert_eq!(pad.scenario.borrow().attempts, [4][..at]);
            assert_eq!(pad.scenario.borrow().commits.len(), at - usize::from(restart));
            assert_eq!(pad.dev.borrow().resets as usize, at);
        }
    }
}

#[test]
fn full_layout_required_before_main_on_restart_only_and_after_commit() {
    let _g = guard();
    let stages = fixtures();
    for fault in ["boot", "base", "main-size", "changed-layout", "short", "magic", "overlap-three",
        "overlap-four", "fifth", "unknown-status", "wrong-id", "nonzero-tail"] {
        for (at, restart) in [(2, false), (3, true), (3, false)] {
            if fault == "changed-layout" && at == 3 && !restart { continue; } // no second query on final return
            let pad = Pad::new(&stages);
            pad.scenario.borrow_mut().restart_main = restart;
            let result = run_update_approved(|n| Ok(Distorted {
                wire: pad.open(), fault: if n == at { fault } else { "ok" }, main_reads: 0,
            }), &stages, ID, &START, &mut |_| {});
            assert!(result.is_err(), "{fault} at {at}, restart {restart}");
            assert_eq!(last_fault().unwrap().code, "inconsistent-stages");
            assert_eq!(pad.scenario.borrow().attempts, [4, 3, 2][..at]);
            assert_eq!(pad.scenario.borrow().commits.len(), at - usize::from(restart));
            assert_eq!(pad.dev.borrow().resets as usize, at);
        }
    }
}

#[test]
fn growth_requires_padding_and_preserves_the_adjacent_ranges() {
    let _g = guard();
    let mut stages = fixtures();
    stages.stages[0].data = &[2; 0x22000];
    assert!(series::approve(ID, &stages, &START).is_err());
    let stages = fixtures();
    let pad = Pad::new(&stages);
    for addr in [0x1000_4000, 0x1002_6000] {
        pad.dev.borrow_mut().memory.insert(addr, vec![0xab; 4096]);
    }
    let logs = pad.update().unwrap();
    assert!(logs[2].iter().any(|op| matches!(op, Op::Data { addr: 0x1002_6000, .. })));
    let d = pad.dev.borrow();
    assert_eq!(d.memory[&0x1000_4000], vec![0xab; 4096]);
    assert_eq!(d.memory[&0x1002_6000], vec![0xff; 4096]);
    assert_eq!(d.memory[&0x1002_7000], vec![3; 4096]);
    drop(d);
    for fault in ["ok", "boot", "overlap-four", "short", "main-size", "unknown-status"] {
        let mut link = Distorted { wire: pad.open(), fault, main_reads: 0 };
        let (read, reset) = probe_with_layout(&mut link, &stages, true, ID, &mut |_| {}, Some(true)).unwrap();
        assert!(reset.is_ok());
        assert_eq!(read.error.is_none(), fault == "ok");
        assert_eq!(pad.scenario.borrow().attempts, [4, 3, 2]);
    }
}

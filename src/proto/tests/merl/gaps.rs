//! A missing reply *number* on success can only prompt a fresh HASH for
//! that address. Losing the actual reply is still terminal.
use super::*;

struct Loss<'a> {
    inner: Wire<'a>,
    mode: &'static str,
    seq: u8,
    losses: usize,
    pending: Option<u32>,
    addr: u32,
    data: u32,
}

fn next(n: u8) -> u8 { if n == 255 { 1 } else { n + 1 } }

impl Link for Loss<'_> {
    fn usb_bcd(&self) -> Option<u16> { self.inner.usb_bcd() }
    fn send(&mut self, p: &[u8]) -> Result<(), String> {
        if p[0] == 12 {
            assert_ne!(p[2], 0);
            if let Some(addr) = self.pending {
                assert_eq!(&p[..2], &[12, 48]);
                assert_eq!(p[4], 3);
                assert_eq!(u32::from_le_bytes(p[5..9].try_into().unwrap()), addr);
                if self.mode == "disconnect" { return Err("lost confirmation".into()); }
            }
            if p[1] == 48 && p[4] == 3 { self.addr = u32::from_le_bytes(p[5..9].try_into().unwrap()); }
        }
        self.inner.send(p)
    }
    fn recv(&mut self, t: Duration) -> Result<Option<Vec<u8>>, String> {
        let Some(mut p) = self.inner.recv(t)? else { return Ok(None); };
        if p[0] == 12 {
            self.seq = next(self.seq);
            if self.pending.take().is_some() {
                assert_eq!(p[4], 3);
                match self.mode {
                    "bad-hash" | "bad-data" | "bad-verification" => p[7] ^= 1,
                    "second-gap" => self.seq = next(self.seq),
                    _ => {}
                }
            } else {
                if p[4] == 4 { self.data += 1; }
                let lose = match self.mode {
                    "bad-hash" | "hash" => self.losses == 0 && p[4] == 3,
                    "many" => p[4] == 4 && self.losses < 16,
                    "over-limit" => p[4] == 4 && self.losses < 17,
                    "verify" | "bad-verification" => self.losses == 0 && p[4] == 3 && self.data > 0
                        && matches!(self.addr, 0x1002_7000 | 0x1000_5000),
                    "begin" => p[4] == 2,
                    "query" => p[4] == 1,
                    "commit" => p[4] == 5,
                    _ => p[4] == 4 && self.data == 1,
                };
                if lose {
                    self.losses += 1;
                    self.seq = next(self.seq);
                    if self.mode == "big-gap" { self.seq = next(self.seq); }
                    if self.mode == "negative" { p[5] = 9; }
                    self.pending = Some(self.addr);
                }
            }
            p[2] = self.seq;
        }
        Ok(Some(p))
    }
}

fn run(pad: &Pad<'_>, mode: &'static str) -> Result<Vec<Vec<Op>>, String> {
    run_update_approved(|_| Ok(Loss {
        inner: pad.open(), mode, seq: 0, losses: 0, pending: None, addr: 0, data: 0,
    }), pad.stages, ID, &START, &mut |_| {})
}

#[test]
fn all_series_stages_reconfirm_single_number_gaps_including_verification() {
    let _g = guard();
    let plan = fixtures();
    for mode in ["data", "hash", "verify", "many"] {
        let pad = Pad::new(&plan);
        run(&pad, mode).unwrap();
        pad.check_complete();
        assert_eq!(pad.dev.borrow().written, 126 + 126 + 33);
        let confirmations = trace_text().matches("confirmed block hash after a single missing sequence number").count();
        assert_eq!(confirmations, if mode == "many" { 48 } else { 3 });
    }
}

#[test]
fn gaps_never_excuse_negative_missing_or_contradictory_replies() {
    let _g = guard();
    let plan = fixtures();
    for mode in ["bad-hash", "bad-data", "bad-verification", "second-gap", "disconnect", "big-gap",
        "negative", "query", "begin", "commit", "over-limit"] {
        let pad = Pad::new(&plan);
        assert!(run(&pad, mode).is_err(), "{mode}");
        assert_eq!(pad.dev.borrow().resets, 0);
        if mode == "commit" {
            assert_eq!(last_fault().unwrap().state, State::CommitUncertain);
        } else {
            assert!(pad.scenario.borrow().commits.is_empty());
            let written = match mode {
                "bad-hash" | "begin" | "query" => 0,
                "over-limit" => 17,
                "bad-verification" => 126,
                _ => 1,
            };
            assert_eq!(pad.dev.borrow().written, written, "{mode}");
        }
    }
}

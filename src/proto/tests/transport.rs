//! Scripted GIP traffic only; no USB or firmware files.
use super::*;

const READ_ERROR: &str = "USB read failed: disconnected";
const WRITE_ERROR: &str = "USB write failed: endpoint stalled";

struct Wire {
    incoming: VecDeque<Vec<u8>>,
    sent: Vec<Vec<u8>>,
    fail_send: Option<usize>,
    window_script: Option<(u16, VecDeque<Vec<u8>>)>,
}

impl Wire {
    fn new(packets: impl IntoIterator<Item = Vec<u8>>) -> Self {
        Self { incoming: packets.into_iter().collect(), sent: vec![], fail_send: None, window_script: None }
    }

    // Grant the first window on FIRST; expose the fault script only on LAST.
    fn after_window(grant: u16, packets: impl IntoIterator<Item = Vec<u8>>) -> Self {
        Self { window_script: Some((grant, packets.into_iter().collect())), ..Self::new([]) }
    }
}

impl Link for Wire {
    fn send(&mut self, p: &[u8]) -> Result<(), String> {
        if self.fail_send == Some(self.sent.len()) { return Err(WRITE_ERROR.into()); }
        self.sent.push(p.to_vec());
        if let Some((grant, script)) = &mut self.window_script {
            match (p[0], p[1]) {
                (0x0c, gip::FLAG_FIRST) => self.incoming.push_back(ack(p[2], 58, *grant)),
                (0x0c, gip::FLAG_LAST) => {
                    self.incoming.append(script);
                    self.window_script = None;
                }
                _ => {}
            }
        }
        Ok(())
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        if self.window_script.is_some() && self.incoming.is_empty() {
            assert!(matches!(timeout, PAUSE_AFTER_WINDOW_ACK | PAUSE_BEFORE_REQUEST));
            return Ok(None);
        }
        self.incoming.pop_front().map(Some).ok_or_else(|| READ_ERROR.into())
    }
}

fn ack(seq: u8, received: u16, window: u16) -> Vec<u8> {
    let [lo, hi] = received.to_le_bytes();
    let [wl, wh] = window.to_le_bytes();
    vec![1, 0x20, seq, 9, 0, 0x0c, 0x20, lo, hi, 0, 0, wl, wh]
}

fn numbered(seq: u8, cmd: u8) -> Vec<u8> { vec![0x0c, 0x30, seq, 2, cmd, 0] }
fn reply(cmd: u8) -> Vec<u8> { numbered(1, cmd) }

// Model 1914, stage 4 block 2: HASH(20), a GIP status(21) during the
// pre-data pause, DATA success(22). Payloads below are synthetic.
#[test]
fn series_interleaved_status_occupies_one_device_sequence_number() {
    let _g = guard();
    let status = vec![3, 0x20, 21, 4, 0, 0, 0, 0];
    let mut wire = Wire::new([numbered(20, 3), status, ack(19, 4104, 0), numbered(22, 4)]);
    let mut s = Session::new(&mut wire);
    s.expected_id = Some(series::SERIES);
    s.wait_reply(3, REPLY_TIMEOUT).unwrap();
    assert!(matches!(s.observe_no_firmware(PAUSE_AFTER_HASH, "unexpected"), Ok(Some(Incoming::Other))));
    assert_eq!(s.wait_data_ack(19, Instant::now()+REPLY_TIMEOUT).unwrap().received, 4104);
    assert_eq!(s.wait_reply(4, REPLY_TIMEOUT).unwrap(), [4,0]);
    assert_eq!(wire.sent, [ack(20,2,0), ack(22,2,0)]);
}

// The stage 2 stop was different: the device ACKed the HASH request,
// but heartbeat 48 arrived with no firmware reply 47. Neither an ACK
// nor a heartbeat can substitute for the missing hash of block 11.
#[test]
fn series_main_missing_hash_never_sends_block_eleven() {
    let _g = guard();
    let mut wire = Wire::new([ack(38,9,0), vec![3,0x20,48,4,0,0,0,0]]);
    let mut s = Session::new(&mut wire);
    s.expected_id = Some(series::SERIES);
    s.device_seq = Some(46);
    s.seq = 38;
    s.cur_stage = Some(2);
    s.record_risk(State::StagePartial);
    let part = PlanStage { stage:2, addr:0x10005000, len:0x22000, ver:(5,23,6), data:&[0;0x22000] };
    assert!(matches!(s.block(&part,10), Err(e) if e.contains("unexpected GIP status sequence")));
    assert_eq!(s.request_ack,None);
    assert_eq!(s.log,[Op::BlockBegin(0x1000f000)]);
    assert_eq!(s.risk.state,State::StagePartial);
    assert_eq!(wire.sent,[vec![12,48,38,9,3,0,0xf0,0,0x10,0,0x10,0,0]]);
}

#[test]
fn last_poll_heartbeat_requires_a_quiet_followup() {
    let _g = guard();
    struct LateHeartbeat { reads: usize, next: Option<Vec<u8>> }
    impl Link for LateHeartbeat {
        fn send(&mut self,_: &[u8])->Result<(),String> { panic!("no sends during pause") }
        fn recv(&mut self, t: Duration)->Result<Option<Vec<u8>>,String> {
            self.reads += 1;
            if self.reads == 1 {
                std::thread::sleep(t);
                return Ok(Some(vec![3,0x20,21,4,0,0,0,0]));
            }
            Ok(self.next.take())
        }
    }
    for next in [None, Some(numbered(22,4)), Some(ack(19,4104,0))] {
        let quiet = next.is_none();
        let mut wire = LateHeartbeat { reads:0, next };
        let mut s = Session::new(&mut wire);
        s.expected_id = Some(series::SERIES);
        s.device_seq = Some(20);
        assert_eq!(s.wait_data_pause(PAUSE_BEFORE_REQUEST, Instant::now()+REPLY_TIMEOUT).is_ok(), quiet);
        assert_eq!(wire.reads, 2);
    }
}

#[test]
fn series_wraps_from_255_to_one_but_not_two_or_zero() {
    let _g = guard();
    for next in [0, 1, 2, 255] {
        let mut wire = Wire::new([numbered(254,3), numbered(255,4), numbered(next,3)]);
        let mut s = Session::new(&mut wire);
        s.expected_id = Some(series::SERIES);
        s.seq = 255;
        assert_eq!([s.next_seq(),s.next_seq()], [255,1]);
        s.wait_reply(3, REPLY_TIMEOUT).unwrap();
        s.wait_reply(4, REPLY_TIMEOUT).unwrap();
        assert_eq!(s.wait_reply(3, REPLY_TIMEOUT).is_ok(), next==1);
    }
}

#[test]
fn no_inferred_skips_or_counter_walk_from_status_traffic() {
    let _g = guard();
    let status = vec![3, 0x20, 21, 4, 0, 0, 0, 0];
    for (id, middle, reply) in [
        (series::SERIES, vec![], 22), (ONE_S, vec![status.clone()], 22),
        (series::SERIES, vec![status[..7].to_vec()], 22),
        (series::SERIES, vec![vec![3,0x20,23,4,0,0,0,0]], 22),
        (series::SERIES, vec![status.clone()], 21),
        (series::SERIES, vec![status.clone(), vec![3,0x20,22,4,0,0,0,0]], 23),
    ] {
        let mut wire = Wire::new([numbered(20,3)].into_iter().chain(middle).chain([numbered(reply,4)]));
        let mut s = Session::new(&mut wire);
        s.expected_id = Some(id);
        s.wait_reply(3, REPLY_TIMEOUT).unwrap();
        assert!(s.wait_reply(4, REPLY_TIMEOUT).is_err());
        assert_eq!(wire.sent, [ack(20,2,0)]);
    }
}

#[test]
fn sequence_gap_exception_is_not_a_substitute_for_a_current_request_ack_or_valid_status() {
    let _g = guard();
    let mut hash = vec![12, 48, 22, 22, 3, 0];
    hash.resize(26, 0);
    for (id, packets) in [
        (ONE_S, vec![ack(2, 9, 0), hash.clone()]),
        (series::SERIES, vec![hash.clone()]),
        (series::SERIES, vec![ack(2, 9, 0), vec![3, 0x20, 21, 4, 0, 0, 0], hash.clone()]),
        (series::SERIES, vec![ack(2, 9, 0), vec![2, 0x20, 21, 0], hash.clone()]),
        (series::SERIES, vec![ack(2, 9, 0), numbered(21, 0x7f), hash]),
    ] {
        let mut wire = Wire::new(packets);
        let mut s = Session::new(&mut wire);
        s.expected_id = Some(id);
        s.device_seq = Some(20);
        assert!(s.block_hash(0x1000_5000).is_err());
        assert!(!s.pending_recheck);
        assert_eq!(wire.sent.len(), 1, "only the initial hash request");
    }
}

#[test]
fn operation_log_counts_only_positively_acknowledged_commits() {
    let _g = guard();
    for status in [None, Some(9), Some(21), Some(3)] {
        let mut wire = Wire::new([ack(2, 1, 0)]);
        if let Some(code) = status { wire.incoming.push_back(vec![0x0c, 0x30, 1, 2, 5, code]); }
        let mut session = Session::new(&mut wire);
        let _ = session.commit();
        let acknowledged = status == Some(3);
        assert_eq!(session.log.contains(&Op::Commit), acknowledged);
        assert_eq!(session.risk.state, if acknowledged { State::StageCommitted } else { State::CommitUncertain });
    }
}

// One 128-byte transfer per host sequence number. Never expose a status
// before the host has actually sent END, including across sequence wrap.
struct ShortTransfer { wire: Wire }
impl Link for ShortTransfer {
    fn send(&mut self, p: &[u8]) -> Result<(), String> {
        self.wire.send(p)?;
        let seq = p[2];
        let queue = &mut self.wire.incoming;
        match (p[0], p[1], p[3]) {
            (0x0c, gip::FLAG_FIRST, _) => {
                if seq == 255 || seq == 0 { queue.push_back(ack(!seq, 128, 0)); }
                queue.push_back(ack(seq, 58, 70));
                if seq == 0 { queue.push_back(vec![0x20]); } // unrelated input between windows
            }
            (0x0c, gip::FLAG_LAST, _) => {
                queue.push_back(ack(seq, 128, 0));
                if seq == 255 { queue.push_back(vec![0x20]); } // unrelated input before a quiet read
            }
            (0x0c, gip::FLAG_MID, 0) => {
                if seq == 255 { queue.push_back(numbered(254, 0x7f)); }
                queue.push_back(numbered(seq, 4));
            }
            _ => {}
        }
        Ok(())
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        if self.wire.incoming.is_empty() {
            let pause = match self.wire.sent.last().unwrap()[1] {
                gip::FLAG_FIRST => PAUSE_AFTER_WINDOW_ACK,
                gip::FLAG_MID => PAUSE_BEFORE_REQUEST,
                gip::FLAG_LAST => PAUSE_BEFORE_END_MARK,
                _ => panic!("unexpected quiet read"),
            };
            assert!((Duration::from_millis(1)..=pause).contains(&timeout));
        }
        Ok(self.wire.incoming.pop_front())
    }
}

#[test]
fn malformed_ack_frames_and_wrong_commands_cannot_open_a_window() {
    let _g = guard();
    let good = ack(2, 58, 512);
    let mut bad = vec![good[..12].to_vec(), [good.as_slice(), &[0]].concat()];
    for index in [1, 3, 4, 6, 9, 10] {
        let mut packet = good.clone();
        packet[index] ^= 1;
        bad.push(packet);
    }
    assert!(bad.iter().all(|p| gip::parse_ack(p).is_none()));
    let mut wrong_command = good;
    wrong_command[5] = 0x0d;
    bad.push(wrong_command);
    for packet in bad {
        clear_fault();
        let mut wire = Wire::new([packet, ack(2, 58, 512)]);
        assert!(Session::new(&mut wire).send_data(&[0; 4104]).is_err());
        assert_eq!(wire.sent.len(), 1);
        assert_eq!(last_fault().unwrap().code, "bad-reply");
    }
}

#[test]
fn malformed_firmware_frames_are_never_acked_or_accepted() {
    let _g = guard();
    for packet in [
        vec![0x0c], vec![0x0c, 0x30, 1, 0], vec![0x0c, 0x20, 1, 2, 4, 0],
        vec![0x0c, 0x30, 1, 2, 4], vec![0x0c, 0x30, 1, 2, 4, 0, 0],
        [vec![0x0c, 0x30, 1, 61], vec![0; 61]].concat(),
    ] {
        let mut wire = Wire::new([packet.clone(), reply(4)]);
        assert!(Session::new(&mut wire).wait_reply(4, REPLY_TIMEOUT).is_err());
        assert!(wire.sent.is_empty());
        let mut wire = Wire::new([packet, ack(2, 58, 512)]);
        assert!(Session::new(&mut wire).send_data(&[0; 4104]).is_err());
        assert_eq!(wire.sent.len(), 1);
    }
}

#[test]
fn only_exact_outstanding_bytes_and_bounded_progress_can_advance_data() {
    let _g = guard();
    for (received, window) in [(0, 512), (57, 512), (59, 512), (4104, 0), (65535, 0), (58, 0), (58, 513)] {
        let mut wire = Wire::new([ack(2, received, window)]);
        let e = Session::new(&mut wire).send_data(&[0; 4104]).unwrap_err();
        assert!(e.contains("invalid data ACK"));
        assert_eq!(wire.sent.len(), 1, "only the initial chunk is safe");
    }
    // After the second packet the host has sent 68 bytes. Reject regressions,
    // duplicates, partial ACKs, skipped bytes and windows crossing the end.
    for (received, window) in [(57, 10), (58, 10), (67, 10), (69, 10), (68, 61), (68, 0)] {
        let mut wire = Wire::after_window(10, [ack(2, received, window)]);
        let e = Session::new(&mut wire).send_data(&[0; 128]).unwrap_err();
        assert!(e.contains("invalid data ACK"));
        assert_eq!(wire.sent.len(), 2);
    }
    let mut wire = Wire::after_window(70, [ack(2, 128, 1)]);
    let e = Session::new(&mut wire).send_data(&[0; 128]).unwrap_err();
    assert!(e.contains("invalid data ACK"));
    assert_eq!(wire.sent.len(), 3, "nonzero final window must not produce an end marker");
}

#[test]
fn sequence_wrap_ignores_other_acks_and_waits_for_status_after_each_end_marker() {
    let _g = guard();
    let mut transfer = ShortTransfer { wire: Wire::new([]) };
    let mut s = Session::new(&mut transfer);
    s.seq = 255;
    s.ts = false;
    for _ in 0..2 {
        assert_eq!(s.send_data(&[0; 128]).unwrap(), [4, 0]);
    }
    let data: Vec<_> = transfer.wire.sent.iter().filter(|p| p[0] == 0x0c).map(|p| (p[2], p[3] & 0x7f)).collect();
    assert_eq!(data, [(255, 58), (255, 58), (255, 12), (255, 0), (0, 58), (0, 58), (0, 12), (0, 0)]);
}

#[test]
fn sequential_strays_cannot_wrap_back_to_a_saved_stage_reply() {
    let _g = guard();
    let dev = fake_dev(&[], (5, 0, 0), Knobs::ok());
    dev.borrow_mut().ver.insert(4, (5, 9, 328));
    let mut wire = Fake::open(&dev);
    let mut s = Session::new(&mut wire);
    s.wait_announce().unwrap();
    let query = [1, 4, 0, 0, 0];
    s.send_fw(&query).unwrap();
    let saved = s.link.out.back().unwrap().clone();
    s.wait_reply(1, REPLY_TIMEOUT).unwrap();
    for _ in 0..7 { s.info_raw().unwrap(); }
    dev.borrow_mut().ver.insert(4, (5, 24, 0));
    s.send_fw(&query).unwrap();
    // Keep the genuine request ACK, then walk the device sequence counter
    // 248 steps to the stale reply, exactly eight requests after saving it.
    let current = s.link.out.pop_back().unwrap();
    assert_eq!(saved[2].wrapping_sub(current[2]), 248);
    for n in 0..248 { s.link.out.push_back(numbered(current[2].wrapping_add(n), 0x7f)); }
    s.link.out.extend([saved, current]);
    assert!(s.wait_reply(1, REPLY_TIMEOUT).unwrap_err().contains("stray"));
    assert_eq!(last_fault().unwrap().code, "bad-reply");
    assert!(s.link.out.len() >= 248, "stop before reaching the stale reply");
}

#[test]
fn strays_are_bounded_across_requests_and_stale_acks_across_wrap() {
    let _g = guard();
    let dev = fake_dev(&[], (5, 0, 0), Knobs { stray: true, ..Knobs::ok() });
    let mut wire = Fake::open(&dev);
    wire.dseq = 255;
    let mut s = Session::new(&mut wire);
    s.wait_announce().unwrap();
    for _ in 0..MAX_SESSION_STRAYS { s.info_raw().unwrap(); }
    assert!(s.info_raw().unwrap_err().contains("stray"));

    let mut wire = Wire::new([ack(255, 128, 0), ack(255, 128, 0), ack(0, 58, 70)]);
    let mut s = Session::new(&mut wire);
    s.seq = 0;
    assert!(s.send_data(&[0; 128]).unwrap_err().contains("stray"));
    assert_eq!(wire.sent.len(), 1);
}

#[test]
fn known_out_of_phase_replies_are_not_ignored_as_strays() {
    let _g = guard();
    for cmd in 1..=5 {
        let mut wire = Wire::new([ack(2, 1, 0), reply(cmd), numbered(2, 0)]);
        assert!(Session::new(&mut wire).info_raw().unwrap_err().contains("out-of-phase"));
        assert_eq!(wire.sent.len(), 1, "no ACK for an out-of-phase reply");
    }
    let mut wire = Wire::new([ack(2, 1, 0), vec![2]]);
    assert!(Session::new(&mut wire).wait_announce().is_err());
}

#[test]
fn small_request_requires_its_own_complete_ack_before_the_reply() {
    let _g = guard();
    for packet in [reply(0), ack(1, 1, 0), ack(2, 0, 0), ack(2, 1, 1)] {
        let mut wire = Wire::new([packet, reply(0)]);
        assert!(Session::new(&mut wire).info_raw().is_err());
        assert_eq!(last_fault().unwrap().code, "bad-reply");
    }
}

#[test]
fn diagnostic_setup_errors_still_attempt_one_reset_on_the_same_link() {
    let _g = guard();
    let mut wire = Wire::new([]);
    let res = probe_session_reset(&mut wire, &[], true, &mut |_| {}).unwrap();
    assert_eq!(res.error.as_deref(), Some(READ_ERROR));
    assert_eq!(wire.sent, [vec![5, 0x20, 2, 1, 7]]);
    let mut wire = Wire::new([]);
    wire.fail_send = Some(0);
    let err = probe_session_reset(&mut wire, &[], true, &mut |_| {}).err().unwrap();
    assert!(err.contains(READ_ERROR) && err.contains(WRITE_ERROR));
}

#[test]
fn real_time_reset_linger_accepts_disconnect_but_rejects_contradictions_after_commit() {
    let _g = guard();
    #[derive(Clone, Copy, PartialEq)]
    enum AfterReset { Disconnect, Refusal, Duplicate, Malformed, Ack, ReadFailure }
    struct Linger { inner: Fake, after: AfterReset, reset: bool }
    impl Link for Linger {
        fn real_time(&self) -> bool { true }
        fn usb_bcd(&self) -> Option<u16> { self.inner.usb_bcd() }
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            assert!(!self.reset, "no ACK, repeated RESET or other send during this linger");
            self.inner.send(p)?;
            if p[0] == 5 && p[4] == 7 {
                self.reset = true;
                self.inner.out.push_back(vec![0x20]); // ordinary input before the fault or disconnect
                match self.after {
                    AfterReset::Refusal => self.inner.reply(&[5, 9]),
                    AfterReset::Duplicate => self.inner.out.push_back(vec![0x0c, 0x30, self.inner.dseq.wrapping_sub(1), 2, 5, 3]),
                    AfterReset::Malformed => self.inner.out.push_back(vec![0x0c]),
                    AfterReset::Ack => self.inner.ack(p[2], 1, 0),
                    _ => {}
                }
            }
            Ok(())
        }
        fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
            if self.reset && self.inner.out.is_empty() {
                return Err(if self.after == AfterReset::ReadFailure { READ_ERROR } else { DISCONNECTED }.into());
            }
            self.inner.recv(timeout)
        }
    }
    let (a, b) = synthetic();
    let stages = fplan(&a, &b);
    for after in [AfterReset::Disconnect, AfterReset::Refusal, AfterReset::Duplicate, AfterReset::Malformed, AfterReset::Ack, AfterReset::ReadFailure] {
        let dev = fake_dev(&stages, (5, 0, 0), Knobs::ok());
        let result = run_synthetic_update(|n| {
            if after != AfterReset::Disconnect { assert_eq!(n, 0, "no new session after a failed linger"); }
            Ok(Linger { inner: Fake::open(&dev), after, reset: false })
        }, &stages, ONE_S, &[(5, 0, 0); 2], &mut |_| {});
        if after == AfterReset::Disconnect {
            assert_eq!(result.unwrap().len(), 3);
            assert_eq!((dev.borrow().resets, dev.borrow().written), (3, 4));
            assert!(last_fault().is_none());
        } else {
            assert!(result.is_err());
            assert_eq!((dev.borrow().resets, dev.borrow().written), (1, 2));
            let f = last_fault().unwrap();
            let code = if after == AfterReset::ReadFailure { "link-error" } else { "bad-reply" };
            assert_eq!((f.code, f.state, f.stage, f.block_addr), (code, State::StageCommitted, Some(2), None));
        }
    }
}

#[test]
fn only_device_loss_after_a_successful_reset_is_expected_and_cleanup_preserves_prior_faults() {
    let _g = guard();
    struct Reset { reset_error: bool, timestamp_error: &'static str, malformed: bool, sends: Vec<u8> }
    impl Link for Reset {
        fn real_time(&self) -> bool { true }
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            self.sends.push(p[0]);
            match p[0] {
                5 if self.reset_error => Err(DISCONNECTED.into()),
                5 => Ok(()),
                0x0d => Err(self.timestamp_error.into()),
                _ => panic!("unexpected send"),
            }
        }
        fn recv(&mut self, _: Duration) -> Result<Option<Vec<u8>>, String> {
            assert!(!self.reset_error);
            Ok(self.malformed.then(|| vec![0x01]))
        }
    }
    for (reset_error, timestamp_error) in [(true, DISCONNECTED), (false, DISCONNECTED), (false, WRITE_ERROR)] {
        let mut wire = Reset { reset_error, timestamp_error, malformed: false, sends: vec![] };
        let mut s = Session::new(&mut wire);
        s.last_ts -= Duration::from_secs(1);
        assert_eq!(s.reset_and_linger().is_ok(), !reset_error && timestamp_error == DISCONNECTED);
        assert_eq!(s.reset_disconnected, !reset_error && timestamp_error == DISCONNECTED);
        assert_eq!(wire.sends, if reset_error { vec![5] } else { vec![5, 0x0d] });
    }
    let mut wire = Reset { reset_error: false, timestamp_error: DISCONNECTED, malformed: true, sends: vec![] };
    let mut s = Session::new(&mut wire);
    s.fault("inconsistent-stages", "primary fault".into(), None);
    assert!(s.reset_and_linger().unwrap_err().contains("malformed GIP"));
    assert_eq!(last_fault().unwrap().code, "inconsistent-stages");
    assert_eq!(wire.sends, [5]);
}

#[test]
fn unsolicited_and_premature_success_replies_never_answer_a_future_request() {
    let _g = guard();
    let mut wire = Wire::new([reply(0), vec![2]]);
    assert!(probe_session(&mut wire, &[], &mut |_| {}).is_err());
    assert!(wire.sent.iter().all(|p| p[0] == 1));

    let mut wire = Wire::new([ack(2, 58, 70), reply(4), ack(2, 128, 0)]);
    let e = Session::new(&mut wire).send_data(&[0; 128]).unwrap_err();
    assert!(e.contains("before the end"));
    assert!(!wire.sent.iter().any(|p| p[0] == 0x0c && p[3] == 0));
}

#[test]
fn queued_replies_stop_before_begin_hash_first_next_block_or_commit() {
    use std::cell::Cell;
    let _g = guard();
    #[derive(Clone, Copy)]
    enum Extra { EarlyAck, Duplicate, Refusal, Malformed }
    struct Queued<'a> {
        inner: Fake,
        after: Option<(u8, usize, Extra)>, // reply command and occurrence in this session
        injected: bool,
        allowed_ack: Option<u8>,
        pauses: &'a Cell<[usize; 3]>,
    }
    impl Link for Queued<'_> {
        fn usb_bcd(&self) -> Option<u16> { self.inner.usb_bcd() }
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            if self.injected {
                // Only the genuine reply ahead of the fault can be acknowledged.
                assert_eq!(p[0], 1, "sent another command with queued firmware traffic");
                assert_eq!(self.allowed_ack.take(), Some(p[2]));
                return Ok(());
            }
            self.inner.send(p)?;
            let Some((cmd, n, extra)) = &mut self.after else { return Ok(()) };
            let Some(reply) = self.inner.out.back() else { return Ok(()) };
            if p[0] != 0x0c || reply[0] != 0x0c || reply[4] != *cmd { return Ok(()); }
            *n -= 1;
            if *n != 0 { return Ok(()); }
            self.injected = true;
            self.allowed_ack = Some(reply[2]);
            match extra {
                Extra::EarlyAck => self.inner.ack(p[2].wrapping_add(1), 58, 512),
                Extra::Duplicate => self.inner.out.push_back(reply.clone()),
                Extra::Refusal => self.inner.reply(&[*cmd, 21]),
                Extra::Malformed => self.inner.out.push_back(vec![0x01]),
            }
            Ok(())
        }
        fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
            if self.inner.out.is_empty() {
                let mut counts = self.pauses.get();
                if let Some(i) = [PAUSE_BEFORE_REQUEST, PAUSE_AFTER_HASH, PAUSE_AFTER_STATUS].iter().position(|p| *p == timeout) {
                    counts[i] += 1;
                    self.pauses.set(counts);
                }
            }
            self.inner.recv(timeout)
        }
    }
    let (a, b) = synthetic();
    let stages = fplan(&a, &b);
    let first = stages[0].addr;
    let last = first + 4096;
    for (after, prefilled, written, state, block) in [
        (Some((1, 4, Extra::Duplicate)), 0, 0, State::Untouched, None),
        (Some((2, 1, Extra::Refusal)), 0, 0, State::StageBegun, None),
        (Some((3, 1, Extra::EarlyAck)), 0, 0, State::StageBegun, Some(first)),
        (Some((4, 1, Extra::Refusal)), 0, 1, State::StagePartial, Some(first)),
        (Some((4, 2, Extra::Duplicate)), 0, 2, State::StagePartial, Some(last)),
        (Some((3, 1, Extra::Duplicate)), 1, 0, State::StageBegun, Some(first)),
        (Some((3, 2, Extra::Refusal)), 2, 1, State::StagePartial, Some(last)),
        (Some((3, 2, Extra::Malformed)), 3, 0, State::StageBegun, Some(last)),
        (None, 2, 3, State::StageCommitted, None),
        (None, 3, 2, State::StageCommitted, None),
    ] {
        let dev = fake_dev(&stages, (5, 0, 0), Knobs::ok());
        if prefilled & 1 != 0 { dev.borrow_mut().memory.insert(first, a[..4096].to_vec()); }
        if prefilled & 2 != 0 { dev.borrow_mut().memory.insert(last, a[4096..].to_vec()); }
        let pauses = Cell::new([0; 3]);
        let result = run_synthetic_update(|n| {
            if after.is_some() { assert_eq!(n, 0, "no reopen"); }
            Ok(Queued { inner: Fake::open(&dev), after, injected: false, allowed_ack: None, pauses: &pauses })
        }, &stages, ONE_S, &[(5, 0, 0); 2], &mut |_| {});
        assert_eq!(dev.borrow().written, written);
        if after.is_some() {
            assert!(result.is_err());
            assert_eq!((dev.borrow().resets, dev.borrow().ver[&2]), (0, (5, 0, 0)));
            let f = last_fault().unwrap();
            assert_eq!((f.code, f.state, f.stage, f.block_addr), ("bad-reply", state, Some(2), block));
        } else {
            assert_eq!(result.unwrap().iter().flatten().filter(|op| **op == Op::Commit).count(), 2);
            let sent = written as usize;
            assert_eq!(pauses.get(), [4 + (4 - sent) + 8 * sent, sent, sent], "short polls around BEGIN, after skips and before LAST");
        }
    }
}

#[test]
fn early_ack_inside_final_window_cannot_authorize_last_or_end() {
    let _g = guard();
    struct Early { inner: Fake, queued: bool }
    impl Link for Early {
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            assert!(!self.queued || p[1] == gip::FLAG_MID && p[3] != 0, "sent LAST or END after premature ACK");
            self.inner.send(p)?;
            if self.inner.payload.len() == 3642 + 58 {
                self.queued = true;
                self.inner.ack(p[2], 4104, 0);
            }
            Ok(())
        }
        fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> { self.inner.recv(timeout) }
    }
    let (a, b) = synthetic();
    let dev = fake_dev(&fplan(&a, &b), (5, 0, 0), Knobs::ok());
    let mut wire = Early { inner: Fake::open(&dev), queued: false };
    let error = Session::new(&mut wire).send_data(&[0; 4104]).unwrap_err();
    assert!(wire.queued && error.contains("unexpected firmware traffic"));
    assert_eq!(dev.borrow().written, 0);
}

#[test]
fn queued_next_window_ack_stops_before_more_data_end_or_commit() {
    use std::cell::Cell;
    let _g = guard();
    struct Windows<'a> {
        inner: Fake,
        early_after: Option<usize>,
        sent: &'a Cell<usize>,
        quiet_reads: &'a Cell<usize>,
    }
    impl Link for Windows<'_> {
        fn usb_bcd(&self) -> Option<u16> { self.inner.usb_bcd() }
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            if self.early_after.is_some() {
                assert!(!p.starts_with(&[0x0c, gip::FLAG_MID]) || p[3] != 0, "END after a premature ACK");
                assert!(!p.starts_with(&[0x0c, 0x30]) || p[4] != 5, "COMMIT after a premature ACK");
            }
            self.inner.send(p)?;
            if p[0] != 0x0c || p[1] == 0x30 { return Ok(()); }
            let got = self.inner.payload.len();
            self.sent.set(got);
            if let Some(at) = self.early_after {
                // In particular, queue ACK(4104, 0) alongside ACK(3642, 462).
                let next = (at + 512).min(4104);
                if got == at {
                    assert_eq!(gip::parse_ack(self.inner.out.back().unwrap()), Some(gip::Ack {
                        cmd: 0x0c, seq: p[2], received: at as u16, window: (next - at) as u16,
                    }));
                    self.inner.ack(p[2], next as u16, (4104 - next).min(512) as u16);
                } else if got == next {
                    self.inner.out.pop_back(); // suppress the genuine replacement if the host sends anyway
                }
            }
            Ok(())
        }
        fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
            if self.inner.out.is_empty() && ![PAUSE_BEFORE_REQUEST, PAUSE_AFTER_HASH, PAUSE_AFTER_STATUS].contains(&timeout) {
                let final_ack = self.inner.payload.len() == 4104;
                assert_eq!(timeout, if final_ack { PAUSE_BEFORE_END_MARK } else { PAUSE_AFTER_WINDOW_ACK });
                self.quiet_reads.set(self.quiet_reads.get() + 1);
            }
            self.inner.recv(timeout)
        }
    }
    let (a, b) = synthetic();
    let stages = fplan(&a, &b);
    for early_after in std::iter::once(None).chain((58..4104).step_by(512).map(Some)) {
        let dev = fake_dev(&stages, (5, 0, 0), Knobs::ok());
        let sent = Cell::new(0);
        let quiet_reads = Cell::new(0);
        let result = run_synthetic_update(|n| {
            if early_after.is_some() { assert_eq!(n, 0, "no reopen after a premature ACK"); }
            Ok(Windows { inner: Fake::open(&dev), early_after, sent: &sent, quiet_reads: &quiet_reads })
        }, &stages, ONE_S, &[(5, 0, 0); 2], &mut |_| {});
        if let Some(at) = early_after {
            assert!(result.unwrap_err().contains("unexpected firmware traffic"));
            assert_eq!(sent.get(), at, "no bytes from the next window");
            assert_eq!((dev.borrow().written, dev.borrow().resets), (0, 0));
            let f = last_fault().unwrap();
            assert_eq!((f.code, f.state, f.stage, f.block_addr), ("bad-reply", State::StagePartial, Some(2), Some(stages[0].addr)));
        } else {
            assert_eq!(result.unwrap().iter().flatten().filter(|op| **op == Op::Commit).count(), 2);
            assert_eq!(dev.borrow().written, 4);
            assert_eq!(quiet_reads.get(), 4 * 9, "eight windows and one END per block");
        }
    }
}

#[test]
fn success_queued_just_after_the_4104_byte_ack_prevents_end_and_commit() {
    let _g = guard();
    struct Premature<'a> { inner: Fake, ended: &'a std::cell::Cell<bool> }
    impl Link for Premature<'_> {
        fn usb_bcd(&self) -> Option<u16> { self.inner.usb_bcd() }
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            if p[0] == 0x0c && p[1] == gip::FLAG_MID && p[3] == 0 {
                self.ended.set(true);
                return Ok(()); // no genuine status on END
            }
            assert!(!p.starts_with(&[0x0c, 0x30]) || p[4] != 5, "no COMMIT after a premature status");
            self.inner.send(p)?;
            if p[0] == 0x0c && p[1] == gip::FLAG_LAST && self.inner.payload.len() == 4104 {
                assert_eq!(self.inner.out.back(), Some(&ack(p[2], 4104, 0)));
                self.inner.reply(&[4, 0]);
            }
            Ok(())
        }
        fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
            self.inner.recv(timeout)
        }
    }
    let (a, b) = synthetic();
    let stages = fplan(&a, &b);
    let dev = fake_dev(&stages, (5, 0, 0), Knobs::ok());
    let ended = std::cell::Cell::new(false);
    let result = run_synthetic_update(|n| {
        assert_eq!(n, 0, "no reopen after a premature status");
        Ok(Premature { inner: Fake::open(&dev), ended: &ended })
    }, &stages, (0x045e, 0x02ea), &[(5, 0, 0); 2], &mut |_| {});
    assert!(result.unwrap_err().contains("before the end"));
    assert!(!ended.get());
    assert_eq!(dev.borrow().resets, 0);
    let f = last_fault().unwrap();
    assert_eq!((f.code, f.state, f.stage, f.block_addr), ("bad-reply", State::StagePartial, Some(2), Some(stages[0].addr)));
}

#[test]
fn pre_end_observation_is_bounded_and_fails_closed_on_noise_errors_or_late_status() {
    let _g = guard();
    for (extra, expected) in [
        (vec![reply(4)], "unexpected firmware traffic"),
        (vec![ack(2, 128, 0)], "unexpected firmware traffic"),
        (vec![vec![0x0c]], "malformed firmware"),
        (vec![vec![0x20]; MAX_PAUSE_READS], "no quiet read"),
        (vec![], READ_ERROR),
    ] {
        let mut wire = Wire::after_window(70, [ack(2, 128, 0), vec![0x20]].into_iter().chain(extra));
        let e = Session::new(&mut wire).send_data(&[0; 128]).unwrap_err();
        assert!(e.contains(expected), "{e}");
        assert_eq!(wire.sent.len(), 3, "neither ACK nor END after unexpected pre-END traffic");
    }

    struct LateStatus;
    impl Link for LateStatus {
        fn send(&mut self, _: &[u8]) -> Result<(), String> { panic!("unexpected ACK or END") }
        fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
            assert_eq!(timeout, PAUSE_BEFORE_END_MARK);
            std::thread::sleep(timeout);
            Ok(Some(reply(4)))
        }
    }
    let mut late = LateStatus;
    let mut s = Session::new(&mut late);
    assert_eq!(s.wait_data_pause(PAUSE_BEFORE_END_MARK, Instant::now() + PAUSE_BEFORE_END_MARK).unwrap_err(), DATA_STALLED);
    assert!(s.wait_data_pause(PAUSE_BEFORE_END_MARK, Instant::now() + DATA_TIMEOUT).unwrap_err().contains("before the end"));
}

struct Late(Option<Vec<u8>>);
impl Link for Late {
    fn send(&mut self, _: &[u8]) -> Result<(), String> { panic!("unexpected send after a late read") }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        std::thread::sleep(timeout + Duration::from_millis(5));
        Ok(self.0.clone())
    }
}

#[test]
fn late_announcement_read_still_rejects_unsolicited_firmware_before_power_on() {
    let _g = guard();
    let timeout = Duration::from_millis(10);
    for packet in [ack(2, 1, 0), reply(0), vec![0x01], vec![0x0c]] {
        clear_fault();
        let mut wire = Late(Some(packet));
        let mut s = Session::new(&mut wire);
        assert!(s.wait_announce_until(Instant::now() + timeout).is_err());
        assert_eq!(last_fault().unwrap().code, "bad-reply");
    }
    for packet in [None, Some(vec![0x20])] {
        let mut wire = Late(packet);
        Session::new(&mut wire).wait_announce_until(Instant::now() + timeout).unwrap();
    }
}

#[test]
fn inter_window_observation_rejects_noise_disconnects_and_late_acks() {
    let _g = guard();
    for (extra, expected) in [
        (vec![vec![0x20]; MAX_PAUSE_READS], "no quiet read"),
        (vec![vec![0x01]], "malformed GIP"),
        (vec![vec![0x20], ack(0, 128, 0)], "unexpected firmware traffic"),
        (vec![], READ_ERROR),
    ] {
        let mut wire = Wire::new([ack(255, 58, 70)].into_iter().chain(extra));
        let mut s = Session::new(&mut wire);
        s.seq = 255;
        assert!(s.send_data(&[0; 128]).unwrap_err().contains(expected));
        assert_eq!(wire.sent.len(), 1, "no next window");
    }
    let mut wire = Late(Some(ack(0, 128, 0)));
    let mut s = Session::new(&mut wire);
    assert_eq!(s.wait_data_pause(PAUSE_AFTER_WINDOW_ACK, Instant::now() + PAUSE_AFTER_WINDOW_ACK).unwrap_err(), DATA_STALLED);
    assert!(s.wait_data_pause(PAUSE_AFTER_WINDOW_ACK, Instant::now() + REPLY_TIMEOUT).unwrap_err().contains("unexpected firmware traffic"));

    // Even a quiet timeout cannot authorize a window beyond its deadline.
    let mut wire = Late(None);
    let deadline = Instant::now() + PAUSE_AFTER_WINDOW_ACK + Duration::from_millis(5);
    assert_eq!(Session::new(&mut wire).wait_data_pause(PAUSE_AFTER_WINDOW_ACK, deadline).unwrap_err(), DATA_STALLED);
}

#[test]
fn block_deadline_covers_end_status_and_status_ack() {
    let _g = guard();
    #[derive(Clone, Copy, PartialEq)]
    enum Delay { None, End, Status, HostAck }
    struct Timed { transfer: ShortTransfer, deadline: Instant, delay: Delay, ended: bool, read_status: bool }
    impl Timed {
        fn delay_at(&self, step: Delay) {
            if self.delay == step {
                std::thread::sleep(self.deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(2));
            }
        }
    }
    impl Link for Timed {
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            self.transfer.send(p)?;
            if p[0] == 0x0c && p[1] == gip::FLAG_MID && p[3] == 0 {
                self.ended = true;
                // The device has already queued a genuine success, even if END returns late.
                assert_eq!(self.transfer.wire.incoming.front(), Some(&numbered(p[2], 4)));
                self.delay_at(Delay::End);
            } else if p[0] == 1 {
                assert!(self.read_status);
                self.delay_at(Delay::HostAck);
            }
            Ok(())
        }
        fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
            if self.ended {
                assert!(self.delay != Delay::End, "no status wait after a late END");
                assert!(timeout <= Duration::from_millis(150), "status must not get a fresh five seconds");
                self.read_status = true;
                self.delay_at(Delay::Status);
            }
            self.transfer.recv(timeout)
        }
    }
    for delay in [Delay::None, Delay::End, Delay::Status, Delay::HostAck] {
        let deadline = Instant::now() + Duration::from_millis(150);
        let mut wire = Timed { transfer: ShortTransfer { wire: Wire::new([]) }, deadline, delay, ended: false, read_status: false };
        let result = Session::new(&mut wire).send_data_until(&[0; 128], deadline);
        assert!(wire.ended);
        match delay {
            Delay::None => assert_eq!(result.unwrap(), [4, 0]),
            Delay::End => assert_eq!(result.unwrap_err(), DATA_STALLED),
            _ => assert!(result.unwrap_err().contains("did not answer")),
        }
        let acked = wire.transfer.wire.sent.iter().any(|p| p[0] == 1);
        assert_eq!(acked, matches!(delay, Delay::None | Delay::HostAck));
    }
}

#[test]
fn late_ack_or_status_cannot_extend_the_deadline() {
    let timeout = Duration::from_millis(5);
    for seq in [1, 2] {
        let mut wire = Late(Some(ack(seq, 58, 512)));
        let mut s = Session::new(&mut wire);
        assert_eq!(s.wait_data_ack(2, Instant::now() + timeout).unwrap_err(), DATA_STALLED);
    }
    let mut wire = Late(Some(reply(4)));
    let e = Session::new(&mut wire).wait_reply(4, timeout).unwrap_err();
    assert!(e.contains("did not answer"));
}

#[test]
fn transport_errors_survive_announcement_stray_replies_and_host_ack_writes() {
    let _g = guard();
    let mut wire = Wire::new([]);
    assert_eq!(probe_session(&mut wire, &[], &mut |_| {}).err().unwrap(), READ_ERROR);
    assert!(wire.sent.is_empty());
    let mut wire = Wire::new([reply(0x7f)]);
    assert_eq!(Session::new(&mut wire).wait_reply(4, REPLY_TIMEOUT).unwrap_err(), READ_ERROR);
    let mut wire = Wire::new([reply(4)]);
    wire.fail_send = Some(0);
    assert_eq!(Session::new(&mut wire).wait_reply(4, REPLY_TIMEOUT).unwrap_err(), WRITE_ERROR);
}

#[test]
fn failed_data_writes_stop_at_the_first_error_including_the_end_marker() {
    for index in 0..4 {
        let mut transfer = ShortTransfer { wire: Wire::new([]) };
        transfer.wire.fail_send = Some(index);
        assert_eq!(Session::new(&mut transfer).send_data(&[0; 128]).unwrap_err(), WRITE_ERROR);
        assert_eq!(transfer.wire.sent.len(), index);
    }
}

#[test]
fn disconnect_waiting_for_a_window_or_final_status_is_a_link_error_at_the_block() {
    let _g = guard();
    struct Interrupted { inner: Fake, on_status: bool, disconnected: bool }
    impl Link for Interrupted {
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            self.inner.send(p)?;
            if p[0] == 0x0c && (if self.on_status { p[3] == 0 } else { p[1] == gip::FLAG_FIRST }) {
                self.disconnected = true;
            }
            Ok(())
        }
        fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
            if self.disconnected { return Err(READ_ERROR.into()); }
            self.inner.recv(timeout)
        }
    }
    let (a, b) = synthetic();
    let stages = fplan(&a, &b);
    for on_status in [false, true] {
        let dev = fake_dev(&stages, (5, 0, 0), Knobs::ok());
        let result = run_update(|n| {
            assert_eq!(n, 0, "a failed transport must not reopen automatically");
            Ok(Interrupted { inner: Fake::open(&dev), on_status, disconnected: false })
        }, &stages, Some((0x045e, 0x02ea)), &mut |_| {});
        assert_eq!(result.err().unwrap(), READ_ERROR);
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.detail.as_str(), f.state), ("link-error", READ_ERROR, State::StagePartial));
        assert_eq!((f.stage, f.block_addr), (Some(2), Some(stages[0].addr)));
        assert_eq!(dev.borrow().written, on_status as u32);
    }
}

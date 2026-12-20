//! The partial stage 2 reported the new size even before COMMIT.
//! Model the full partition map and leave sentinels on either side.
use super::*;

mod continuation;

struct MainWire<'a> { wire: Wire<'a>, fault: &'static str, session: usize }
impl Link for MainWire<'_> {
    fn usb_bcd(&self) -> Option<u16> { Some(if self.fault == "old-usb" { 0x0509 } else { 0x0517 }) }
    fn send(&mut self, p: &[u8]) -> Result<(),String> {
        if p.starts_with(&[12,48]) && p[4] == 2 { assert_eq!(p[5],2); }
        self.wire.send(p)
    }
    fn recv(&mut self, t:Duration) -> Result<Option<Vec<u8>>,String> {
        let Some(mut p) = self.wire.recv(t)? else { return Ok(None); };
        if p.starts_with(&[12,48]) {
            match p[4] {
                0 => if self.fault != "small-write" { p[12..16].copy_from_slice(&4096u32.to_le_bytes()); },
                1 => {
                    let stage = p[6];
                    let (mut base, mut len): (u32,u32) = match stage {
                        1 => (0x10000000,0x5000),
                        2 => (0x10005000,if matches!(p[12], 0 | 23) && self.fault != "size-not-kept" { 0x22000 } else { 0x21000 }),
                        3 | 4 => (0x10027000,0x7e000),
                        5..=7 => {
                            p[5] = 2;
                            p[10..].fill(0);
                            if self.fault == "unknown-status" { p[5]=9; }
                            if self.fault == "wrong-id" { p[6]=1; }
                            if self.fault != "fifth" { return Ok(Some(p)); }
                            p[5]=0;
                            (0x10026000,0x1000)
                        }
                        _ => unreachable!(),
                    };
                    match (self.fault,stage) {
                        ("overlap",3) | ("overlap-four",4) => base -= 4096,
                        ("larger-boot",1) => len += 4096,
                        ("base",2) => base += 4096,
                        ("short",2) => len -= 4096,
                        ("missing-tail",2) => return Ok(Some(p)),
                        ("changed-layout",2) if self.wire.pad.scenario.borrow().queries >= 10 => len -= 4096,
                        ("regression",4) if self.session > 0 => p[12]=9,
                        _ => (),
                    }
                    p[3]=26;
                    for word in [0x1a253a45u32,base,len] { p.extend_from_slice(&word.to_le_bytes()); }
                }
                2 if self.fault == "restart" && self.session == 0 => p[5]=3,
                _ => (),
            }
        }
        Ok(Some(p))
    }
}
fn pad_for<'a>(plan: &'a Plan<'a>) -> Pad<'a> {
    let pad=Pad::new(plan);
    {
        let mut d=pad.dev.borrow_mut();
        for (i,v) in [(1,OLD),(4,NEW_4),(3,NEW),(5,ZERO),(6,ZERO),(7,ZERO)] { d.ver.insert(i,v); }
        // Pending page still contains bytes from the old application.
        for i in 0..36 { d.memory.insert(0x10004000+i*4096,vec![0xab;4096]); }
    }
    pad
}
fn run(pad:&Pad<'_>, fault: &'static str) -> Result<Vec<Vec<Op>>,String> {
    let u=recovery::main_update(pad.stages,&[OLD,NEW_4,NEW])?;
    update_sessions(|session| Ok(MainWire {wire:pad.open(),fault,session}), pad.stages,u,&mut |_|{})
}

#[test]
#[ignore="private MERL image; deferred stage 2 only"]
fn only_deferred_main_can_change_and_all_versions_and_sizes_must_return() {
    let _g=guard();
    let (_,data)=image_file();
    let plan=plan(&data).unwrap();
    for bad in [START,FINISH,series::RESTARTED_FOUR,[OLD,NEW_4,ZERO],[OLD,OLD_4,NEW]] {
        assert!(recovery::main_update(&plan,&bad).is_err());
    }
    assert!(recovery::main_update(&fixtures(),&[OLD,NEW_4,NEW]).is_err()); // non-padding
    for mode in ["ok","restart"] {
        let pad=pad_for(&plan);
        let mut wire=MainWire {wire:pad.open(),fault:mode,session:0};
        let (probe,reset)=probe_with_layout(&mut wire,&plan,true,ID,&mut |_|{},Some(false)).unwrap();
        assert!(reset.is_ok() && probe.error.is_none());
        assert!(pad.scenario.borrow().attempts.is_empty());
        let logs=run(&pad,mode).unwrap();
        let d=pad.dev.borrow();
        assert_eq!(d.written,34);
        assert_eq!(pad.scenario.borrow().commits,[2]);
        assert_eq!(d.memory[&0x10004000],vec![0xab;4096]);
        assert_eq!(d.memory[&0x10027000],vec![0xab;4096]);
        assert!(plan.iter().all(|s|d.ver[&s.stage]==s.ver));
        assert_eq!(logs.iter().flatten().filter(|op|matches!(op,Op::Commit)).count(),1);
        drop(d);
        let mut verify=MainWire {wire:pad.open(),fault:mode,session:2};
        let (read,reset)=probe_with_layout(&mut verify,&plan,true,ID,&mut |_|{},Some(true)).unwrap();
        assert!(reset.is_ok() && read.error.is_none());
        assert!(read.stages.iter().map(|s|s.ver.unwrap()).eq(FINISH));
    }
    for fault in ["old-usb","overlap","overlap-four","larger-boot","base","short","missing-tail","unknown-status",
        "wrong-id","fifth","changed-layout","small-write","busy","other-version","size-not-kept","regression"] {
        let pad=pad_for(&plan);
        if fault=="busy" { pad.scenario.borrow_mut().busy=Some(2); }
        if fault=="other-version" { pad.dev.borrow_mut().ver.insert(3,OLD); }
        assert!(run(&pad,fault).is_err(),"{fault}");
        let late=matches!(fault,"size-not-kept"|"regression");
        assert_eq!(pad.dev.borrow().written,if late {34} else {0},"{fault}");
        assert_eq!(pad.scenario.borrow().attempts.len(),usize::from(late || fault=="busy"),"{fault}");
    }
}

#[test]
fn invalid_partition_probe_resets_without_begin() {
    let _g=guard();
    let plan=fixtures();
    for fault in ["overlap","larger-boot","small-write","missing-tail","fifth","unknown-status","base"] {
        let pad=pad_for(&plan);
        let mut wire=MainWire {wire:pad.open(),fault,session:0};
        let (read,reset)=probe_with_layout(&mut wire,&plan,true,ID,&mut |_|{},Some(false)).unwrap();
        assert!(reset.is_ok() && read.error.is_some(),"{fault}");
        assert_eq!(pad.dev.borrow().resets,1);
        assert!(pad.scenario.borrow().attempts.is_empty());
    }
}

#[test]
#[ignore="private MERL image; stop without automatic retry"]
fn deferred_main_interruption_or_lost_commit_never_restarts_transfer() {
    let _g=guard();
    let (_,data)=image_file();
    let plan=plan(&data).unwrap();
    for n in 1..=34 {
        for after in [false,true] {
            let pad=pad_for(&plan);
            pad.scenario.borrow_mut().interrupt=Some((n,after));
            assert!(run(&pad,"ok").unwrap_err().contains("simulated disconnect"));
            assert_eq!(last_fault().unwrap().state,State::StagePartial);
            assert_eq!(pad.dev.borrow().resets,0);
            assert_eq!(pad.scenario.borrow().attempts,[2]);
            assert!(pad.scenario.borrow().commits.is_empty());
        }
    }
    let pad=pad_for(&plan);
    pad.scenario.borrow_mut().lose_commit_ack=Some(2);
    assert!(run(&pad,"ok").is_err());
    assert_eq!(last_fault().unwrap().state,State::CommitUncertain);
    assert_eq!(pad.scenario.borrow().attempts,[2]);
}

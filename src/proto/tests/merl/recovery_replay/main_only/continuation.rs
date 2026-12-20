use super::*;

fn prior<'a>(plan:&'a Plan<'a>) -> Pad<'a> {
    let pad=pad_for(plan);
    {
        let mut d=pad.dev.borrow_mut();
        d.ver.insert(2,ZERO);
        for (i,b) in plan[0].data.chunks_exact(4096).take(10).enumerate() {
            d.memory.insert(plan[0].addr+i as u32*4096,b.to_vec());
        }
    }
    pad
}

struct Continued<'a> { inner:MainWire<'a>, hashes:usize }
impl Link for Continued<'_> {
    fn usb_bcd(&self)->Option<u16>{ self.inner.usb_bcd() }
    fn send(&mut self,p:&[u8])->Result<(),String> {
        if p[0]==5 { assert_eq!(p[4],7); assert_eq!(self.inner.wire.pad.scenario.borrow().commits,[2]); }
        if p.starts_with(&[12,48]) {
            assert_ne!(p[4],2,"unexpected BEGIN");
            if p[4]==3 {
                self.hashes+=1;
                if self.inner.fault=="expired" && self.hashes==11 {
                    self.inner.wire.pad.dev.borrow_mut().k.hash=Some(9);
                }
            }
            if p[4]==5 { assert!(self.hashes>=68); }
        }
        self.inner.send(p)
    }
    fn recv(&mut self,t:Duration)->Result<Option<Vec<u8>>,String> { self.inner.recv(t) }
}
fn resume(pad:&Pad<'_>, mode:&'static str)->Result<Vec<Vec<Op>>,String>{
    recovery::tail::finish(|n| {
        assert_eq!(n,0);
        let mut wire=pad.open();
        if mode!="new-announcement" { wire.link.out.clear(); }
        // The previous BEGIN is still active in this model. Simulate a lost
        // update context separately with status 9 on HASH or DATA.
        pad.dev.borrow_mut().pending=Some((2,NEW));
        Ok(Continued{inner:MainWire {wire,fault:mode,session:0},hashes:0})
    },pad.stages,&[ZERO,NEW_4,NEW],&mut |_| {})
}
#[test]
#[ignore="private MERL image"]
fn same_connection_only_sends_missing_tail_then_rechecks_all_hashes() {
    let _g=guard();
    let (_,data)=image_file();
    let plan=plan(&data).unwrap();
    for skip in [false,true] {
        let pad=prior(&plan);
        if skip { pad.dev.borrow_mut().memory.insert(0x10026000,vec![0xff;4096]); }
        let mut logs=resume(&pad,"ok").unwrap();
        assert!(recovery::tail::tail_committed(&logs));
        assert_eq!(pad.dev.borrow().written,if skip {23} else {24});
        assert_eq!(pad.dev.borrow().ver[&2],NEW);
        assert_eq!(pad.dev.borrow().resets,1);
        assert!(pad.scenario.borrow().attempts.is_empty());
        assert_eq!(pad.scenario.borrow().commits,[2]);
        let addrs:Vec<_>=logs[0].iter().filter_map(|op|if let Op::Data{addr,..}=op {Some(*addr)}else{None}).collect();
        assert_eq!(addrs.first(),Some(&0x1000f000));
        assert!(addrs.iter().all(|a|(0x1000f000..0x10027000).contains(a)));
        assert_eq!(pad.dev.borrow().memory[&0x10027000],vec![0xab;4096]);
        logs[0].pop();
        assert!(!recovery::tail::tail_committed(&logs));
    }
}
#[test]
#[ignore="private MERL image"]
fn no_begin_or_reset_if_context_prefix_layout_or_commit_is_uncertain() {
    let _g=guard();
    let (_,data)=image_file();
    let plan=plan(&data).unwrap();
    for mode in ["new-announcement","stray","old-usb","overlap","fifth","larger-boot","size-not-kept","wrong-version","wrong-prefix","expired","status9","lost-commit","rejected-commit","bad-readback"] {
        let pad=prior(&plan);
        match mode {
            "stray"=>pad.dev.borrow_mut().k.stray=true,
            "wrong-prefix"=>pad.dev.borrow_mut().memory.get_mut(&0x1000e000).unwrap()[18]^=1,
            "wrong-version"=>{pad.dev.borrow_mut().ver.insert(2,OLD);},
            "status9"=>pad.dev.borrow_mut().k.not_in_progress_at_block=Some(1),
            "bad-readback"=>pad.scenario.borrow_mut().damage_block=Some(11),
            "lost-commit"=>pad.scenario.borrow_mut().lose_commit_ack=Some(2),
            "rejected-commit"=>pad.dev.borrow_mut().k.commit=[5,9],
            _=>(),
        }
        assert!(resume(&pad,mode).is_err(),"{mode}");
        let commit=matches!(mode,"lost-commit"|"rejected-commit");
        assert_eq!(pad.dev.borrow().written,if commit || mode=="bad-readback" {24} else if mode=="status9" {1} else {0},"{mode}");
        assert_eq!(pad.dev.borrow().resets,0);
        assert!(pad.scenario.borrow().attempts.is_empty());
        assert_eq!(pad.scenario.borrow().commits.len(),usize::from(commit));
        assert_eq!(last_fault().unwrap().state,if commit {State::CommitUncertain} else {State::StagePartial});
    }
    for i in 1..=24 {
        for after in [false,true] {
            let pad=prior(&plan);
            pad.scenario.borrow_mut().interrupt=Some((i,after));
            assert!(resume(&pad,"ok").unwrap_err().contains("simulated disconnect"));
            assert_eq!(pad.dev.borrow().resets,0);
            assert_eq!(pad.dev.borrow().written,if after {i} else {i-1});
            assert!(pad.scenario.borrow().attempts.is_empty());
            assert!(pad.scenario.borrow().commits.is_empty());
        }
    }
}

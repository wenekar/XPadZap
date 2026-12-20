//! Same-enumeration continuation of the recorded stage 2 transfer. No
//! new BEGIN or power command, no retry, and no reset before COMMIT ACK.
use super::*;

const PARTIAL: [Version;3] = [INCOMPLETE, (5,23,330), (5,23,6)];

fn verify<L:Link>(s:&mut Session<L>, main:&PlanStage<'_>, count:usize) -> Result<(),String> {
    // Fresh hash requests only, never route a mismatch into DATA. This
    // pass runs before continuing and again for *all* pages before COMMIT.
    s.verify_block_gaps = false;
    for i in 0..count {
        let addr = main.addr + (i as u32)*4096;
        s.cur_block = Some(addr);
        s.wait_quiet(PAUSE_BEFORE_REQUEST,None,"traffic before stage 2 verification")?;
        let mut request = vec![3];
        request.extend_from_slice(&addr.to_le_bytes());
        request.extend_from_slice(&4096u32.to_le_bytes());
        s.send_fw(&request)?;
        let reply = s.wait_reply(3,REPLY_TIMEOUT)?;
        if reply.len()!=22 || reply[..2]!=[3,0] || reply[2..]!=sha1_of(&main.data[i*4096..(i+1)*4096]) || s.strays!=0 {
            return s.fail("verify-failed",format!("stage 2 block {} not confirmed",i+1),reply.get(1).copied());
        }
    }
    s.cur_block=None;
    Ok(())
}

fn transfer<L:Link>(s:&mut Session<L>, plan:&Plan<'_>, on:&mut dyn FnMut(Event)) -> Result<(),String> {
    s.expected_id = Some(series::SERIES);
    s.seq = 81; // after the no-reset preflight (67..=80)
    s.continuation = true;
    s.ts = false;
    s.cur_stage = Some(2);
    s.record_risk(State::StagePartial);
    if s.link.usb_bcd()!=Some(0x0517) { return s.fail("inconsistent-stages","unexpected USB firmware".into(),None); }
    s.wait_quiet(PAUSE_BEFORE_REQUEST,None,"traffic before stage 2 continuation")?;
    let info=s.info_raw()?;
    if let Err((code,reason)) = validate_info(&info,s.expected_id) { return s.fail(code,reason,None); }
    if let Err(e)=series::check_main_info(&info).and_then(|_|series::check_other_partitions(s)) {
        return s.fail("inconsistent-stages",e,None);
    }
    for i in [1,2,0] {
        let stage=plan[i].stage;
        if query_checked(s,stage,Some(true))? != PARTIAL[i] {
            return s.fail("inconsistent-stages",format!("stage {stage} changed since the prefix read"),None);
        }
    }
    let main=&plan[0];
    verify(s,main,10)?;
    on(Event::Info("confirmed stage 2 blocks 1-10 on this connection".into()));
    s.wait_quiet(PAUSE_BEFORE_REQUEST,None,"unexpected traffic after prefix")?;
    if stop_requested() { return s.fail("stopped","stopped before stage 2 continuation".into(),None); }
    // Once transfers start, defer graceful cancellation through the commit
    // and restart. Status 9 is terminal even for the first continued block.
    s.verify_block_gaps = true;
    for i in 10..34 {
        let pause=match s.block(main,i,false)? {
            Block::Skipped => PAUSE_BEFORE_REQUEST,
            Block::Written => PAUSE_AFTER_STATUS,
            Block::NotInProgress => return not_in_progress(s),
        };
        if s.pending_recheck || s.strays!=0 { return s.fail("bad-reply","uncertain stage 2 block".into(),None); }
        on(Event::Block {stage:2,done:i as u32+1,total:34});
        s.wait_quiet(pause,None,"unexpected firmware traffic after stage 2 block")?;
    }
    if !s.log.iter().any(|op| matches!(op,Op::Data {..})) {
        return s.fail("inconsistent-stages","no new stage 2 DATA acknowledged; not committing".into(),None);
    }
    verify(s,main,34)?;
    on(Event::Info("confirmed all 34 stage 2 hashes before commit".into()));
    s.wait_quiet(PAUSE_BEFORE_REQUEST,None,"traffic before stage 2 commit")?;
    if !s.commit()? { return not_in_progress(s); }
    on(Event::Info("stage 2 commit acknowledged; restarting for verification".into()));
    s.reset_and_linger()
}

pub(crate) fn tail_committed(logs:&[Vec<Op>]) -> bool {
    let [log]=logs else {return false;};
    let mut expected=0x1000f000u32;
    let mut last=None;
    let mut sent=false;
    for op in log {
        match *op {
            Op::Info | Op::Query(_) if expected==0x1000f000 => (),
            Op::BlockBegin(addr) if addr==expected && addr<0x10027000 => {last=Some(addr);expected+=4096;}
            Op::Data{addr,..} if last.take()==Some(addr) => sent=true,
            Op::Commit | Op::Reset(7) => (),
            _ => return false,
        }
    }
    sent && expected==0x10027000 && log.ends_with(&[Op::Commit,Op::Reset(7)])
        && log.iter().filter(|op| matches!(op,Op::Commit|Op::Reset(_))).count()==2
}

pub(in crate::proto) fn finish<L:Link>(mut open:impl UpdateConnections<L>,plan:&Plan<'_>,live:&[Version],on:&mut dyn FnMut(Event)) -> Result<Vec<Vec<Op>>,String> {
    trace_reset();
    clear_fault();
    if live!=PARTIAL || series::approve(Some(series::SERIES),plan,&series::START).is_err()
        || plan[0].data[0x21000..].iter().any(|&b|b!=0xff) {
        return Err(refuse_approval("wrong stage 2 continuation image or snapshot"));
    }
    if stop_requested() { return Err(STOP_BEFORE_CLAIM.into()); }
    let mut raw=open.open(0,false)?;
    trace_note("stage 2 continuation from block 11, no BEGIN");
    let mut link=Traced {inner:&mut raw};
    let mut s=Session::new(&mut link);
    if let Err(error)=transfer(&mut s,plan,on) {
        if s.fault_code.is_none() { s.fault(classify(&error),error.clone(),None); }
        trace_note(&format!("STOPPED: {error}"));
        return Err(error);
    }
    if s.reset_disconnected {open.observed_disconnect();}
    Ok(vec![s.log])
}

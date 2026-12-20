use super::*;

// Omit a number, not a host response. The next HASH must be fresh and for
// the exact same address. Never permit DATA, a new block or COMMIT first.
struct Loss<'a> {
    inner: Wire<'a>, mode: &'static str, seq: u8, losses: usize,
    pending: Option<u32>, addr: u32, data: u32,
}
impl Link for Loss<'_> {
    fn usb_bcd(&self) -> Option<u16> { self.inner.usb_bcd() }
    fn send(&mut self, p: &[u8]) -> Result<(),String> {
        if p[0] == 12 {
            if let Some(addr) = self.pending {
                assert_eq!(&p[0..2], &[12,48]);
                assert_eq!(p[4], 3);
                assert_eq!(u32::from_le_bytes(p[5..9].try_into().unwrap()), addr);
                if self.mode == "disconnect" { return Err("lost confirmation".into()); }
            }
            if p[1] == 48 && p[4] == 3 { self.addr = u32::from_le_bytes(p[5..9].try_into().unwrap()); }
        }
        self.inner.send(p)
    }
    fn recv(&mut self,t:Duration)->Result<Option<Vec<u8>>,String> {
        let Some(mut p) = self.inner.recv(t)? else { return Ok(None); };
        if p[0] == 12 {
            let next = |n:u8| if n == 255 {1} else {n+1};
            self.seq = next(self.seq);
            if self.pending.take().is_some() {
                assert_eq!(p[4],3);
                match self.mode {
                    "bad-hash" | "bad-second-hash" => p[7] ^= 1,
                    "second-gap" => self.seq = next(self.seq),
                    _ => {}
                }
            } else {
                if p[4] == 4 { self.data += 1; }
                let lose = match self.mode {
                    "bad-hash" | "hash" => self.losses == 0 && p[4] == 3,
                    "many" => p[4] == 4 && self.losses < 13,
                    "over-limit" => p[4] == 4 && self.losses < 17,
                    "begin" => p[4] == 2,
                    "commit" => p[4] == 5,
                    _ => p[4] == 4 && self.data == 1,
                };
                if lose {
                    self.losses += 1;
                    self.seq = next(self.seq);
                    if self.mode == "big-gap" { self.seq = next(self.seq); }
                    if self.mode == "negative" { p[5]=9; }
                    self.pending = Some(self.addr);
                }
            }
            p[2]=self.seq;
        }
        Ok(Some(p))
    }
}

fn prepare(pad:&Pad<'_>, corrupt:Option<usize>) {
    let four=&pad.stages[1];
    let mut d=pad.dev.borrow_mut();
    d.ver.insert(3,ZERO);
    for (i,bytes) in four.data.chunks_exact(4096).take(5).enumerate() {
        let mut b=bytes.to_vec();
        if corrupt==Some(i) { b[1]^=1; }
        d.memory.insert(four.addr+i as u32*4096,b);
    }
}
fn run(pad:&Pad<'_>, mode:&'static str) -> Result<Vec<Vec<Op>>,String> {
    let mut u=recovery::legacy_update(pad.stages,&series::RESTARTED_FOUR)?;
    u.require_four_prefix=5;
    update_sessions(|_| Ok(Loss {inner:pad.open(),mode,seq:0,losses:0,pending:None,addr:0,data:0}), pad.stages, u, &mut |_|{})
}

#[test]
#[ignore="requires private MERL image"]
fn five_blocks_and_independent_confirmation_before_progress() {
    let _g=guard();
    let (_,data)=image_file();
    let plan=plan(&data).unwrap();
    for i in 0..5 {
        let pad=Pad::new(&plan);
        prepare(&pad,Some(i));
        assert!(run(&pad,"data").is_err());
        assert_eq!(last_fault().unwrap().code,"prefix-mismatch");
        assert_eq!(pad.dev.borrow().written,0);
    }
    for mode in ["data","hash","many","bad-hash","bad-second-hash","second-gap","disconnect","big-gap","negative","begin","commit","over-limit"] {
        let pad=Pad::new(&plan);
        prepare(&pad,None);
        pad.scenario.borrow_mut().restart_four=true;
        let result=run(&pad,mode);
        if matches!(mode,"data"|"hash"|"many") {
            let logs=result.unwrap();
            assert!(commit_count(&logs)==3);
            assert_eq!(pad.dev.borrow().written,222);
            check_return(&pad);
        } else {
            assert!(result.is_err(),"{mode}");
            if mode=="commit" { assert_eq!(last_fault().unwrap().state,State::CommitUncertain); }
            else {
                assert!(pad.scenario.borrow().commits.is_empty());
                assert_eq!(pad.dev.borrow().written,match mode {"bad-hash"|"begin"=>0,"over-limit"=>17,_=>1},"{mode}");
            }
        }
    }
}
fn commit_count(logs:&[Vec<Op>])->usize { logs.iter().flatten().filter(|op| matches!(op,Op::Commit)).count() }

#[test]
#[ignore="requires private MERL image"]
fn five_block_continuation_stops_on_each_interruption() {
    let _g=guard();
    let (_,data)=image_file();
    let plan=plan(&data).unwrap();
    for n in 1..=222 {
        for after in [false,true] {
            let pad=Pad::new(&plan);
            prepare(&pad,None);
            pad.scenario.borrow_mut().interrupt=Some((n,after));
            assert!(run(&pad,"many").unwrap_err().contains("simulated disconnect"));
            assert_eq!(last_fault().unwrap().state,State::StagePartial);
            let d=pad.dev.borrow();
            assert_eq!(d.written,if after {n} else {n-1});
            assert_eq!(d.resets as usize,pad.scenario.borrow().commits.len());
        }
    }
}

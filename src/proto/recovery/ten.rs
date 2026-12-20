//! Read only the interrupted prefix on an already-powered controller.
//! No power, LED, timestamp, BEGIN, DATA, COMMIT or reset on any outcome.
use super::*;

struct ReadOnly<'a,L>(&'a mut L);
impl<L: Link> Link for ReadOnly<'_,L> {
    fn send(&mut self, packet: &[u8]) -> Result<(),String> {
        let allowed = match packet {
            [1,32,_,9,0,12,32,_,0,0,0,0,0] | [12,48,_,1,0] => true,
            [12,48,_,5,1,2..=4,0,0,0] => true,
            [12,48,_,9,3,a,b,c,d,0,16,0,0] => {
                let addr = u32::from_le_bytes([*a,*b,*c,*d]);
                (0x10005000..0x1000f000).contains(&addr) && addr % 4096 == 0
            }
            _ => false,
        };
        if !allowed { return Err("not a stage 2 prefix read".into()); }
        self.0.send(packet)
    }
    fn recv(&mut self,t:Duration) -> Result<Option<Vec<u8>>,String> { self.0.recv(t) }
}

fn quiet<L: Link>(s:&mut Session<L>) -> Result<(),String> {
    if stop_requested() { return Err("prefix check stopped".into()); }
    s.wait_quiet(PAUSE_BEFORE_REQUEST,None,"unexpected firmware traffic before read")?;
    if stop_requested() { return Err("prefix check stopped".into()); }
    Ok(())
}

pub(crate) fn read_ten<L: Link>(link: &mut L, plan:&Plan<'_>, matched:&mut usize) -> Result<Vec<(u32,Version,Option<(u32,u32)>)>,String> {
    *matched = 0;
    series::approve(Some(series::SERIES),plan,&series::START)?;
    if link.usb_bcd() != Some(0x0517) { return Err("unexpected USB version".into()); }
    let mut bounded = ReadOnly(link);
    let mut s = Session::new(&mut bounded);
    s.ts = false;
    s.seq = 67; // the earlier prefix and layout inspections used 39..=66
    s.expected_id = Some(series::SERIES);
    quiet(&mut s)?;
    let info = s.info_raw()?;
    check_info(&info,Some(series::SERIES))?;
    series::check_main_info(&info)?;
    for (i,block) in plan[0].data.chunks_exact(4096).take(10).enumerate() {
        quiet(&mut s)?;
        let addr = plan[0].addr + 4096*i as u32;
        let mut request = vec![3];
        request.extend_from_slice(&addr.to_le_bytes());
        request.extend_from_slice(&4096u32.to_le_bytes());
        s.send_fw(&request)?;
        let reply = s.wait_reply(3,REPLY_TIMEOUT)?;
        if reply.len()!=22 || reply[..2]!=[3,0] {
            return Err(format!("no valid hash for block {} (status {:?})",i+1,reply.get(1)));
        }
        if reply[2..] != sha1_of(block) { return Err(format!("stage 2 block {} does not match",i+1)); }
        *matched += 1;
    }
    let mut parts = Vec::new();
    for stage in [2,4,3] {
        quiet(&mut s)?;
        let r = s.query_raw(stage)?;
        let v = parse_query_reply(&r,stage).ok_or("invalid component response")?;
        let partition = (r.len()==26 && r[14..18]==0x1a25_3a45u32.to_le_bytes()).then(|| (
            u32::from_le_bytes(r[18..22].try_into().unwrap()), u32::from_le_bytes(r[22..26].try_into().unwrap())));
        parts.push((stage,v,partition));
    }
    quiet(&mut s)?;
    if s.strays != 0 || *matched != 10 { return Err("incomplete or noisy prefix read".into()); }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Script { sent: usize, packets:std::collections::VecDeque<Vec<u8>>, mode: &'static str }
    impl Link for Script {
        fn usb_bcd(&self) -> Option<u16> { Some(0x0517) }
        fn send(&mut self,p:&[u8])->Result<(),String> {
            if p[0] == 1 { return Ok(()); }
            self.sent += 1;
            assert_eq!(p[2] as usize,66+self.sent);
            let mut reply = vec![p[4],0];
            match p[4] {
                0 => reply.extend_from_slice(&[2,0,0x5e,4,0x12,11,0,16,0,0]),
                3 => {
                    assert_eq!(u32::from_le_bytes(p[5..9].try_into().unwrap()),0x10005000+(self.sent as u32-2)*4096);
                    reply.extend_from_slice(&sha1_of(&[2;4096]));
                    if self.sent==11 {
                        match self.mode { "wrong"=>reply[2]^=1, "refused"=>reply[1]=9, _=>{} }
                    }
                }
                1 => { reply.extend_from_slice(&p[5..9]);reply.extend_from_slice(&[5,0,23,0,6,0,0,0]); }
                _ => panic!("unexpected operation"),
            }
            self.packets.push_back(vec![1,32,p[2],9,0,12,32,p[3],0,0,0,0,0]);
            let mut r=vec![12,48,self.sent as u8,reply.len() as u8];
            r.extend(reply);
            if self.mode=="gap" && self.sent==11 { r[2]+=1; }
            self.packets.push_back(r);
            Ok(())
        }
        fn recv(&mut self,_:Duration)->Result<Option<Vec<u8>>,String> { Ok(self.packets.pop_front()) }
    }
    #[test]
    fn ten_reads_never_start_an_update_or_reset() {
        let _guard=crate::proto::tests::guard();
        let plan=crate::proto::tests::merl::fixtures();
        for mode in ["ok","wrong","refused","gap"] {
            let mut wire=Script{sent:0,packets:Default::default(),mode};
            let mut matched=0;
            let result=read_ten(&mut wire,&plan,&mut matched);
            assert_eq!(result.is_ok(),mode=="ok");
            assert_eq!((wire.sent,matched),if mode=="ok" {(14,10)} else {(11,9)});
            let mut bounded=ReadOnly(&mut wire);
            for op in [vec![5,32,1,1,7],vec![12,48,1,1,5],vec![12,48,1,1,2],vec![12,240,1,0],
                       vec![12,48,1,9,3,0,240,0,16,0,16,0,0]] {
                assert!(bounded.send(&op).is_err());
            }
        }
    }
}

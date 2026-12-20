//! GIP (Xbox accessory protocol) framing used by the firmware-update commands.
//!
//! Large messages (a 4 KB flash block is 4104 bytes: u32 stage, u32 address, 4096 data bytes)
//! are split into 64-byte USB packets with a fixed 6-byte header:
//!     [cmd] [flags] [seq] [length varint] [offset varint]      (data follows, 58 bytes per packet)
//! flags: 0xf0 first chunk (offset field = TOTAL length), 0xa0 middle, 0xb0 last chunk of a window.
//! The device paces the transfer with ACK packets that open a "window" of bytes:
//!     01 20 <seq> 09 00 <cmd> 20 <received u16> 00 00 <window u16>
//! Observed: after the first chunk the device opens a 512-byte window; the final window is the remainder.
//! Varints are 7-bit little-endian with the high bit as continuation; to keep the header at 6 bytes the
//! length is padded to two bytes (0x80|n, 0x00) when the offset needs only one.

pub const CHUNK_DATA: usize = 58;
pub const MAX_WINDOW: usize = 512;

pub const FLAG_FIRST: u8 = 0xf0;
pub const FLAG_MID: u8 = 0xa0;
pub const FLAG_LAST: u8 = 0xb0;

fn varint2(v: usize) -> [u8; 2] { [((v & 0x7f) as u8) | 0x80, (v >> 7) as u8] }
pub fn varint2_pub(v: usize) -> [u8; 2] { varint2(v) }

fn header(cmd: u8, flags: u8, seq: u8, len: usize, off: usize) -> Vec<u8> {
    assert!(off < 0x4000 && len < 0x80);
    let mut h = vec![cmd, flags, seq];
    if off < 0x80 {
        h.push((len as u8) | 0x80);
        h.push(0x00);
        h.push(off as u8);
    } else {
        h.push(len as u8);
        h.extend_from_slice(&varint2(off));
    }
    h
}

/// The first packet: carries the total length in the offset field.
pub fn first_chunk(cmd: u8, seq: u8, payload: &[u8]) -> Vec<u8> {
    let n = payload.len().min(CHUNK_DATA);
    let total = varint2(payload.len());
    let mut p = vec![cmd, FLAG_FIRST, seq, n as u8, total[0], total[1]];
    p.extend_from_slice(&payload[..n]);
    p
}

/// Packets for one window starting at `offset`, `window` bytes long (the last packet carries FLAG_LAST).
pub fn window_chunks(cmd: u8, seq: u8, payload: &[u8], offset: usize, window: usize) -> Vec<Vec<u8>> {
    let end = (offset + window).min(payload.len());
    let mut out = Vec::new();
    let mut o = offset;
    while o < end {
        let n = (end - o).min(CHUNK_DATA);
        let last = o + n == end;
        let mut p = header(cmd, if last { FLAG_LAST } else { FLAG_MID }, seq, n, o);
        p.extend_from_slice(&payload[o..o + n]);
        out.push(p);
        o += n;
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
pub struct Ack { pub cmd: u8, pub seq: u8, pub received: u16, pub window: u16 }

pub fn parse_ack(p: &[u8]) -> Option<Ack> {
    let &[0x01, 0x20, seq, 0x09, 0, cmd, 0x20, lo, hi, 0, 0, win_lo, win_hi] = p else { return None; };
    Some(Ack { cmd, seq, received: u16::from_le_bytes([lo, hi]), window: u16::from_le_bytes([win_lo, win_hi]) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replays tests/golden/chunks_block.txt (headers only, captured from a real stage-2 write).
    /// Host chunks and device ACKs must interleave exactly as in the capture.
    #[test]
    fn matches_capture() {
        let golden = include_str!("../tests/golden/chunks_block.txt");
        let payload = vec![0xAAu8; 4104];
        let mut lines = golden.lines().filter(|l| !l.starts_with('#'));
        let mut offset = 0usize;
        let mut expect_first = true;
        let mut acks = 0;
        let mut chunks = 0;
        while let Some(line) = lines.next() {
            // build the next window from our encoder
            let pkts = if expect_first { vec![first_chunk(0x0c, 0xf1, &payload)] }
                       else { window_chunks(0x0c, 0xf1, &payload, offset, MAX_WINDOW) };
            let mut got = pkts.iter();
            let mut cur = line.to_string();
            loop {
                let mut it = cur.split(' ');
                match it.next().unwrap() {
                    "C" => {
                        let len: usize = it.next().unwrap().parse().unwrap();
                        let hdr = it.next().unwrap();
                        let p = got.next().expect("encoder produced fewer packets than the capture");
                        assert_eq!(p.len(), len, "length of chunk {chunks}");
                        let h: String = p[..6].iter().map(|b| format!("{b:02x}")).collect();
                        assert_eq!(h, hdr, "header of chunk {chunks}");
                        chunks += 1;
                    }
                    "A" => {
                        assert!(got.next().is_none(), "encoder produced more packets than the capture window");
                        let raw: Vec<u8> = (0..13).map(|i| u8::from_str_radix(&cur[2 + i * 2..4 + i * 2], 16).unwrap()).collect();
                        let ack = parse_ack(&raw).unwrap();
                        assert_eq!((ack.cmd, ack.seq), (0x0c, 0xf1));
                        offset += pkts.iter().map(|p| p.len() - 6).sum::<usize>();
                        assert_eq!(ack.received as usize, offset);
                        assert_eq!(ack.window as usize, (payload.len() - offset).min(MAX_WINDOW));
                        expect_first = false;
                        acks += 1;
                        break;
                    }
                    _ => panic!("bad golden line"),
                }
                match lines.next() { Some(l) => cur = l.to_string(), None => break }
            }
        }
        assert_eq!(offset, 4104, "final ACK must confirm the whole 4104-byte message");
        assert!(acks >= 9 && chunks > 70);
    }
}

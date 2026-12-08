mod common;

use common::*;
use padwire_proto::{MAGIC, MsgType, VERSION, decode};

// xorshift64 replays the same datagrams on every run without a dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn fill(&mut self, buf: &mut [u8]) {
        buf.iter_mut().for_each(|b| *b = self.next() as u8);
    }
}

#[test]
fn random_bytes_never_decode() {
    let (psk, key) = (psk(), session_key());
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..100_000 {
        let mut buf = vec![0; rng.below(100)];
        rng.fill(&mut buf);
        assert!(decode(&buf, &psk, Some(&key)).is_err());
        assert!(decode(&buf, &psk, None).is_err());
    }
}

#[test]
fn random_bodies_behind_valid_headers_never_decode() {
    let (psk, key) = (psk(), session_key());
    let mut rng = Rng(0xd1b5_4a32_d192_ed03);
    let kinds = [
        MsgType::Hello,
        MsgType::HelloAck,
        MsgType::State,
        MsgType::Switch,
        MsgType::Feedback,
    ];
    for _ in 0..100_000 {
        let kind = kinds[rng.below(kinds.len())];
        let mut buf = vec![0; kind.wire_len()];
        rng.fill(&mut buf);
        buf[0..2].copy_from_slice(&MAGIC);
        buf[2] = VERSION;
        buf[3] = kind as u8;
        assert!(decode(&buf, &psk, Some(&key)).is_err());
    }
}

#[test]
fn mutated_messages_never_decode() {
    let (psk, key) = (psk(), session_key());
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let encoded = all_encoded();
    for _ in 0..100_000 {
        let good = &encoded[rng.below(encoded.len())];
        let mut buf = good.clone();
        for _ in 0..=rng.below(4) {
            let i = rng.below(buf.len());
            buf[i] ^= (rng.next() as u8) | 1;
        }
        if rng.below(4) == 0 {
            buf.truncate(rng.below(buf.len() + 1));
        }
        // Flips of one byte can cancel out and give the valid message back.
        assert!(buf == *good || decode(&buf, &psk, Some(&key)).is_err());
    }
}

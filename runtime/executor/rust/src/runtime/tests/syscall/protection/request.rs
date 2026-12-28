use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct Request {
    pub number: u64,
    pub arguments: [u64; 6],
}

impl Request {
    pub fn destructive() -> Vec<Self> {
        let mut requests = Vec::new();
        for (address, length) in [(STUB, ALIGN), (STUB + ALIGN, ALIGN), (STUB, 2 * ALIGN)] {
            requests.extend([
                Self::map(address, length),
                Self {
                    number: libc::SYS_mprotect as u64,
                    arguments: [address, length, libc::PROT_READ as u64, 0, 0, 0],
                },
                Self {
                    number: libc::SYS_munmap as u64,
                    arguments: [address, length, 0, 0, 0, 0],
                },
            ]);
        }
        // 后半才命中 stub 协议；必须在清掉低位别名/普通 guest 哨兵之前拒绝。
        requests.push(Self {
            number: libc::SYS_munmap as u64,
            arguments: [0, STUB + 2 * ALIGN, 0, 0, 0, 0],
        });
        requests
    }

    fn map(address: u64, length: u64) -> Self {
        Self {
            number: libc::SYS_mmap as u64,
            arguments: [
                address,
                length,
                (libc::PROT_READ | libc::PROT_WRITE) as u64,
                (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED) as u64,
                u64::MAX,
                0,
            ],
        }
    }

    pub fn guest_map() -> Self {
        Self::map(GUEST, ALIGN)
    }

    pub fn benign() -> Self {
        Self {
            number: libc::SYS_getpid as u64,
            arguments: [0; 6],
        }
    }

    pub fn expect(self, peer: Peer, result: i64) {
        let sequence = peer.publish(self.number, self.arguments);
        assert_eq!(
            peer.wait(sequence, Duration::from_secs(2)).unwrap(),
            result as u64,
            "real service reply for {self:?}"
        );
        assert_eq!(
            peer.ack_seq().load(Ordering::Acquire) & abi::MAPPING_SEQ_MASK,
            sequence
        );
    }
}

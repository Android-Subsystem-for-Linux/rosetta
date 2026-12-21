//! Deterministic Exp-Golomb RBSP bit writer/reader with Annex-B EBSP framing.

pub struct BitWriter {
    buf: Vec<u8>,
    cur: u8,
    bit_pos: u8,
}

impl BitWriter {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
            cur: 0,
            bit_pos: 0,
        }
    }

    pub fn write_u1(&mut self, bit: u32) {
        if (bit & 1) != 0 {
            self.cur |= 1u8 << (7 - self.bit_pos);
        }
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            self.buf.push(self.cur);
            self.cur = 0;
            self.bit_pos = 0;
        }
    }

    pub fn write_bits(&mut self, val: u32, nbits: u32) {
        for i in (0..nbits).rev() {
            self.write_u1((val >> i) & 1);
        }
    }

    pub fn write_ue(&mut self, val: u32) {
        self.write_ue_u64(u64::from(val));
    }

    pub fn write_ue_u64(&mut self, val: u64) {
        let code = val.saturating_add(1);
        let bits = 64 - code.leading_zeros();
        for _ in 0..(bits - 1) {
            self.write_u1(0);
        }
        for i in (0..bits).rev() {
            self.write_u1(((code >> i) & 1) as u32);
        }
    }

    pub fn write_se(&mut self, val: i32) {
        let code: u64 = if val > 0 {
            (u64::from(val as u32) << 1) - 1
        } else {
            u64::from(val.unsigned_abs()) << 1
        };
        self.write_ue_u64(code);
    }

    pub fn finish_rbsp(mut self) -> Vec<u8> {
        self.write_u1(1);
        if self.bit_pos != 0 {
            self.buf.push(self.cur);
        }
        self.buf
    }
}

/// Appends `00 00 00 01` + `hdr` + EBSP(`rbsp`) with Annex-B `0x03` emulation-prevention bytes.
pub fn emit_annexb_nalu_into(out: &mut Vec<u8>, hdr: &[u8], rbsp: &[u8]) {
    out.reserve(4 + hdr.len() + rbsp.len() + 8);
    out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    out.extend_from_slice(hdr);
    let mut zeros = 0u32;
    for &b in rbsp {
        if zeros >= 2 && b <= 0x03 {
            out.push(0x03);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0x00 { zeros + 1 } else { 0 };
    }
}

/// Emits `00 00 00 01` + `hdr` + EBSP(`rbsp`) with Annex-B `0x03` emulation-prevention bytes.
pub fn emit_annexb_nalu(hdr: &[u8], rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + hdr.len() + rbsp.len() + 8);
    emit_annexb_nalu_into(&mut out, hdr, rbsp);
    out
}

pub struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_pos: u8,
    zero_run: u32,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_pos: 0,
            zero_run: 0,
        }
    }

    pub fn byte_pos(&self) -> usize {
        self.byte_pos
    }

    pub fn try_read_u1(&mut self) -> Option<u32> {
        if self.bit_pos == 0 {
            if self.byte_pos >= self.data.len() {
                return None;
            }
            if self.zero_run >= 2 && self.data[self.byte_pos] == 0x03 {
                self.byte_pos += 1;
                self.zero_run = 0;
            }
            if self.byte_pos >= self.data.len() {
                return None;
            }
        } else if self.byte_pos >= self.data.len() {
            return None;
        }
        let b = self.data[self.byte_pos];
        let bit = u32::from((b >> (7 - self.bit_pos)) & 1);
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            self.bit_pos = 0;
            self.byte_pos += 1;
            self.zero_run = if b == 0x00 { self.zero_run + 1 } else { 0 };
        }
        Some(bit)
    }

    pub fn try_read_bits(&mut self, nbits: u32) -> Option<u32> {
        if nbits > 32 {
            return None;
        }
        let mut val = 0u32;
        for _ in 0..nbits {
            val = (val << 1) | self.try_read_u1()?;
        }
        Some(val)
    }

    pub fn try_skip_bits(&mut self, nbits: u32) -> bool {
        for _ in 0..nbits {
            if self.try_read_u1().is_none() {
                return false;
            }
        }
        true
    }

    pub fn try_read_ue_u64(&mut self) -> Option<u64> {
        let mut zeros = 0u32;
        loop {
            let bit = self.try_read_u1()?;
            if bit != 0 {
                break;
            }
            zeros += 1;
            if zeros >= 63 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let mut suffix = 0u64;
        for _ in 0..zeros {
            suffix = (suffix << 1) | u64::from(self.try_read_u1()?);
        }
        Some(((1u64 << zeros) - 1) + suffix)
    }

    pub fn try_read_ue(&mut self) -> Option<u32> {
        let val = self.try_read_ue_u64()?;
        u32::try_from(val).ok()
    }

    pub fn try_read_se(&mut self) -> Option<i32> {
        let code = self.try_read_ue_u64()?;
        let signed = if (code & 1) != 0 {
            ((code + 1) >> 1) as i64
        } else {
            -((code >> 1) as i64)
        };
        i32::try_from(signed).ok()
    }

    /// Consumes H.265 `byte_alignment()` (`1` followed by zero bits to the next byte boundary).
    pub fn try_read_byte_alignment(&mut self) -> bool {
        if self.try_read_u1() != Some(1) {
            return false;
        }
        while self.bit_pos != 0 {
            if self.try_read_u1() != Some(0) {
                return false;
            }
        }
        true
    }

    pub fn read_u1(&mut self) -> u32 {
        self.try_read_u1().unwrap_or(0)
    }

    pub fn read_bits(&mut self, nbits: u32) -> u32 {
        let mut val = 0u32;
        for _ in 0..nbits {
            val = (val << 1) | self.read_u1();
        }
        val
    }

    pub fn read_ue(&mut self) -> u32 {
        let mut zeros = 0u32;
        while self.byte_pos < self.data.len() && self.read_u1() == 0 && zeros < 31 {
            zeros += 1;
        }
        if zeros == 0 {
            return 0;
        }
        ((1u32 << zeros) - 1) + self.read_bits(zeros)
    }

    pub fn read_ue_u64(&mut self) -> u64 {
        let mut zeros = 0u32;
        while self.byte_pos < self.data.len() && self.read_u1() == 0 && zeros < 63 {
            zeros += 1;
        }
        if zeros == 0 {
            return 0;
        }
        let mut suffix = 0u64;
        for _ in 0..zeros {
            suffix = (suffix << 1) | u64::from(self.read_u1());
        }
        ((1u64 << zeros) - 1) + suffix
    }

    pub fn read_se(&mut self) -> i32 {
        let code = self.read_ue_u64();
        if (code & 1) != 0 {
            ((code + 1) >> 1) as i32
        } else {
            -((code >> 1) as i64) as i32
        }
    }
}

/// Returns byte offset past an optional Annex-B start code (`00 00 01` or `00 00 00 01`).
pub fn skip_start_code(p: &[u8]) -> usize {
    if p.len() >= 4 && p[0] == 0 && p[1] == 0 && p[2] == 0 && p[3] == 1 {
        4
    } else if p.len() >= 3 && p[0] == 0 && p[1] == 0 && p[2] == 1 {
        3
    } else {
        0
    }
}

/// Appends a slice NALU to `dst`, prepending an Annex-B 4-byte start code if absent.
pub fn append_annexb_slice(dst: &mut Vec<u8>, src: &[u8]) {
    if skip_start_code(src) == 0 {
        dst.extend_from_slice(&[0, 0, 0, 1]);
    }
    dst.extend_from_slice(src);
}

/// Reads an unaligned POD value from the prefix of `data` when enough bytes are present.
#[cfg(any(all(target_os = "linux", not(test)), test))]
pub(crate) fn read_pod<T: Copy>(data: &[u8]) -> Option<T> {
    if data.len() < std::mem::size_of::<T>() {
        return None;
    }
    // SAFETY: `data` has at least `size_of::<T>()` bytes and `T` is a plain-old-data C struct.
    Some(unsafe { std::ptr::read_unaligned(data.as_ptr().cast::<T>()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_golomb_round_trip_with_emulation_prevention() {
        let mut w = BitWriter::with_capacity(64);
        w.write_bits(0x00, 8);
        w.write_bits(0x00, 8);
        w.write_bits(0x01, 8); // forces emulation-prevention 0x03 byte
        w.write_ue(0);
        w.write_ue(1);
        w.write_ue(42);
        w.write_ue(255);
        w.write_se(-13);
        w.write_se(7);
        let rbsp = w.finish_rbsp();
        assert!(!rbsp.is_empty());

        let nalu = emit_annexb_nalu(&[0x67], &rbsp);
        assert!(nalu.len() > 8);
        assert_eq!(&nalu[0..5], &[0x00, 0x00, 0x00, 0x01, 0x67]);
        assert_eq!(&nalu[5..9], &[0x00, 0x00, 0x03, 0x01]);
        assert_eq!(skip_start_code(&nalu), 4);

        let mut r = BitReader::new(&nalu[5..]);
        assert_eq!(r.read_bits(8), 0x00);
        assert_eq!(r.read_bits(8), 0x00);
        assert_eq!(r.read_bits(8), 0x01);
        assert_eq!(r.read_ue(), 0);
        assert_eq!(r.read_ue(), 1);
        assert_eq!(r.read_ue(), 42);
        assert_eq!(r.read_ue(), 255);
        // Signed -13 -> code 26, +7 -> code 13.
        assert_eq!(r.read_ue(), 26);
        assert_eq!(r.read_ue(), 13);
    }

    #[test]
    fn skip_start_code_variants() {
        assert_eq!(skip_start_code(&[0, 0, 0, 1, 0x65]), 4);
        assert_eq!(skip_start_code(&[0, 0, 1, 0x65]), 3);
        assert_eq!(skip_start_code(&[0x65, 0x88]), 0);
        assert_eq!(skip_start_code(&[]), 0);

        let mut annexb = Vec::new();
        append_annexb_slice(&mut annexb, &[0x65, 0x88]);
        assert_eq!(annexb, &[0, 0, 0, 1, 0x65, 0x88]);
        append_annexb_slice(&mut annexb, &[0, 0, 1, 0x41]);
        assert_eq!(annexb, &[0, 0, 0, 1, 0x65, 0x88, 0, 0, 1, 0x41]);

        assert_eq!(
            read_pod::<u32>(&[0x78, 0x56, 0x34, 0x12, 0xff]),
            Some(0x1234_5678u32.to_le())
        );
        assert_eq!(read_pod::<u32>(&[0x78, 0x56, 0x34]), None);
    }

    #[test]
    fn write_se_and_write_ue_handle_extreme_i32_and_u32_without_overflow() {
        let mut w = BitWriter::with_capacity(64);
        let values = [
            0i32,
            1,
            -1,
            i32::MAX / 2,
            i32::MAX / 2 + 1,
            i32::MAX,
            i32::MIN,
        ];
        for v in values {
            w.write_se(v);
        }
        w.write_ue(u32::MAX);
        let rbsp = w.finish_rbsp();

        let mut r = BitReader::new(&rbsp);
        for v in values {
            assert_eq!(r.read_se(), v);
        }
        assert_eq!(r.read_ue_u64(), u64::from(u32::MAX));
    }
}

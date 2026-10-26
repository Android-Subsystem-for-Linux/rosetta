//! 独立原生指令与 Linux UAPI 故障采样，不经 DBT 生成对照。

use std::io;

mod parent;
pub(in crate::runtime::tests) use parent::reference;

const MAGIC: u64 = 0x4e41_5449_5645_4553;
const PACKET_BYTES: usize = 200;

#[derive(Clone, Copy, Debug)]
pub(in crate::runtime::tests) enum Access {
    Load,
    Store,
    StoreByte,
    ExclusiveByte,
    ComparePair,
}

impl Access {
    pub(in crate::runtime::tests) fn capture(self) {
        let Ok(directory) = std::env::var("SHIM_EMIT_DIR") else {
            return;
        };
        let start = match self {
            Self::Load => shim_esr_control_load as *const () as usize,
            Self::Store => shim_esr_control_store as *const () as usize,
            Self::StoreByte => shim_esr_control_store_byte as *const () as usize,
            Self::ExclusiveByte => shim_esr_control_exclusive_byte as *const () as usize,
            Self::ComparePair => shim_esr_control_pair as *const () as usize,
        };
        let length = self.resume() as usize + 4 - start;
        // SAFETY: begin/site/ret 均为同一个存活静态汇编短函数的标签，范围不含外部代码。
        let code = unsafe { std::slice::from_raw_parts(start as *const u8, length) };
        let directory = std::path::Path::new(&directory);
        std::fs::create_dir_all(directory).unwrap();
        std::fs::write(directory.join(format!("native-{self:?}.code")), code).unwrap();
    }

    fn site(self) -> u64 {
        match self {
            Self::Load => shim_esr_control_load_site as *const () as u64,
            Self::Store => shim_esr_control_store as *const () as u64,
            Self::StoreByte => shim_esr_control_store_byte as *const () as u64,
            Self::ExclusiveByte => shim_esr_control_exclusive_site as *const () as u64,
            Self::ComparePair => shim_esr_control_pair_site as *const () as u64,
        }
    }

    fn resume(self) -> u64 {
        self.site()
            + if matches!(self, Self::ExclusiveByte) {
                8
            } else {
                4
            }
    }

    /// # Safety
    /// 调用方持有访存范围；ComparePair 需要16个可读写字节和真实LSE。
    /// 预期可能故障时必须已安装与该指令匹配的捕获处置。
    pub(in crate::runtime::tests) unsafe fn enter(self, address: *mut u8, value: u64) {
        // SAFETY: 调用方保证映射活期与有效访问，或已安装预期故障的捕获处置；
        // 每个原生短函数只使用 ABI 易失寄存器。
        unsafe {
            match self {
                Self::Load => shim_esr_control_load(address),
                Self::Store => shim_esr_control_store(value, address),
                Self::StoreByte => shim_esr_control_store_byte(value, address),
                Self::ExclusiveByte => shim_esr_control_exclusive_byte(value, address),
                Self::ComparePair => shim_esr_control_pair(address),
            }
        }
    }
}

#[derive(Debug)]
pub(in crate::runtime::tests) struct Observation {
    pub signal: i32,
    pub code: i32,
    pub address: u64,
    pub pc: u64,
    pub expected_pc: u64,
    pub syndrome: Option<u64>,
    pub base: u64,
    pub mask: u64,
    pub siginfo: [u8; 128],
}

fn decode(bytes: [u8; PACKET_BYTES], access: Access) -> io::Result<Observation> {
    let packet: [u64; 9] =
        core::array::from_fn(|i| u64::from_ne_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap()));
    if packet[0] != MAGIC || packet[6] > 1 {
        return Err(io::Error::other(format!(
            "invalid native packet {packet:x?}"
        )));
    }
    Ok(Observation {
        signal: packet[1] as i32,
        code: packet[2] as i32,
        address: packet[3],
        pc: packet[4],
        expected_pc: access.site(),
        syndrome: (packet[6] != 0).then_some(packet[5]),
        base: packet[7],
        mask: packet[8],
        siginfo: bytes[72..].try_into().unwrap(),
    })
}

core::arch::global_asm!(
    ".text",
    ".global shim_esr_control_load",
    ".hidden shim_esr_control_load",
    "shim_esr_control_load: mov x1,x0",
    ".global shim_esr_control_load_site",
    ".hidden shim_esr_control_load_site",
    "shim_esr_control_load_site: ldr x1,[x1]",
    "ret",
    ".global shim_esr_control_store",
    ".hidden shim_esr_control_store",
    "shim_esr_control_store: str x0,[x1]",
    "ret",
    ".global shim_esr_control_store_byte",
    ".hidden shim_esr_control_store_byte",
    "shim_esr_control_store_byte: strb w0,[x1]",
    "ret",
    ".global shim_esr_control_exclusive_byte",
    ".hidden shim_esr_control_exclusive_byte",
    "shim_esr_control_exclusive_byte: ldxrb w0,[x1]",
    ".global shim_esr_control_exclusive_site",
    ".hidden shim_esr_control_exclusive_site",
    "shim_esr_control_exclusive_site: stxrb w2,w0,[x1]",
    "cbnz w2,shim_esr_control_exclusive_byte",
    "ret",
    ".global shim_esr_control_pair",
    ".hidden shim_esr_control_pair",
    "shim_esr_control_pair: mov x4,x0",
    "mov x0,xzr",
    "mov x1,xzr",
    "mov x2,xzr",
    "mov x3,xzr",
    ".global shim_esr_control_pair_site",
    ".hidden shim_esr_control_pair_site",
    "shim_esr_control_pair_site: .inst 0x4860fc82", // CASPAL X0,X1,X2,X3,[X4].
    "ret",
);

unsafe extern "C" {
    fn shim_esr_control_load(address: *mut u8);
    fn shim_esr_control_load_site();
    fn shim_esr_control_store(value: u64, address: *mut u8);
    fn shim_esr_control_store_byte(value: u64, address: *mut u8);
    fn shim_esr_control_exclusive_byte(value: u64, address: *mut u8);
    fn shim_esr_control_exclusive_site();
    fn shim_esr_control_pair(address: *mut u8);
    fn shim_esr_control_pair_site();
}

unsafe fn snapshot(
    signal: i32,
    info: *mut libc::siginfo_t,
    raw: *mut libc::c_void,
) -> [u8; PACKET_BYTES] {
    // SAFETY: The kernel's SA_SIGINFO callback supplies initialized siginfo/ucontext.
    let (code, address, context) = unsafe {
        (
            (*info).si_code,
            (*info).si_addr() as u64,
            &*raw.cast::<libc::ucontext_t>(),
        )
    };
    let machine = &context.uc_mcontext;
    const START: usize = (core::mem::offset_of!(libc::mcontext_t, pstate) + 8).next_multiple_of(16);
    const _: () = assert!(core::mem::size_of::<libc::mcontext_t>() >= START + 4096);
    // SAFETY: START identifies the fixed 4096-byte Linux arm64 extension area.
    let records = unsafe { (machine as *const libc::mcontext_t).cast::<u8>().add(START) };
    let (mut offset, mut esr, mut present) = (0, 0, 0);
    while offset + 8 <= 4096 {
        // SAFETY: The loop bounds cover both u32 header fields.
        let (magic, size) = unsafe {
            (
                records.add(offset).cast::<u32>().read_unaligned(),
                records.add(offset + 4).cast::<u32>().read_unaligned() as usize,
            )
        };
        if magic == 0 && size == 0 {
            break;
        }
        if size < 16 || !size.is_multiple_of(16) || size > 4096 - offset {
            // SAFETY: This fatal test-handler path performs no Rust unwinding.
            unsafe { libc::_exit(94) };
        }
        if magic == 0x4553_5201 {
            if size != 16 || present != 0 {
                // SAFETY: Invalid kernel record terminates this isolated test process.
                unsafe { libc::_exit(95) };
            }
            // SAFETY: ESR_MAGIC has the validated 16-byte record size.
            esr = unsafe { records.add(offset + 8).cast::<u64>().read_unaligned() };
            present = 1;
        }
        offset += size;
    }
    let mask = (1..=64).fold(0u64, |mask, signal| {
        // SAFETY: uc_sigmask is the live kernel-supplied pre-handler signal mask.
        mask | (u64::from(unsafe { libc::sigismember(&context.uc_sigmask, signal) } == 1)
            << (signal - 1))
    });
    let words = [
        MAGIC,
        signal as u64,
        code as u64,
        address,
        machine.pc,
        esr,
        present,
        machine.regs[1],
        mask,
    ];
    let mut packet = [0; PACKET_BYTES];
    for (word, bytes) in words.iter().zip(packet[..72].as_chunks_mut::<8>().0) {
        bytes.copy_from_slice(&word.to_ne_bytes());
    }
    // SAFETY: Linux initializes the full 128-byte siginfo passed to the handler;
    // the destination slice has that exact size and does not overlap the source.
    unsafe { std::ptr::copy_nonoverlapping(info.cast::<u8>(), packet[72..].as_mut_ptr(), 128) };
    packet
}

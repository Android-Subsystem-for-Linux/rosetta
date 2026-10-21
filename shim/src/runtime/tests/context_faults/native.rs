//! 独立原生指令与 Linux UAPI 故障采样，不经 DBT 生成对照。

use std::io;

mod parent;
pub(in crate::runtime::tests) use parent::reference;

const MAGIC: u64 = 0x4e41_5449_5645_4553;

#[derive(Debug)]
pub(in crate::runtime::tests) struct Observation {
    pub signal: i32,
    pub code: i32,
    pub address: u64,
    pub pc: u64,
    pub expected_pc: u64,
    pub syndrome: Option<u64>,
    pub base: u64,
}

fn decode(bytes: [u8; 64], store: bool) -> io::Result<Observation> {
    let packet: [u64; 8] =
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
        expected_pc: expected_pc(store),
        syndrome: (packet[6] != 0).then_some(packet[5]),
        base: packet[7],
    })
}

fn expected_pc(store: bool) -> u64 {
    if store {
        shim_esr_control_store as *const () as u64
    } else {
        shim_esr_control_load_site as *const () as u64
    }
}

unsafe fn enter(store: bool, address: *mut u8, value: u64) {
    unsafe {
        if store {
            shim_esr_control_store(value, address);
        } else {
            shim_esr_control_load(address);
        }
    }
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
);

unsafe extern "C" {
    fn shim_esr_control_load(address: *mut u8);
    fn shim_esr_control_load_site();
    fn shim_esr_control_store(value: u64, address: *mut u8);
}

unsafe fn snapshot(signal: i32, info: *mut libc::siginfo_t, raw: *mut libc::c_void) -> [u64; 8] {
    let code = unsafe { (*info).si_code };
    let address = unsafe { (*info).si_addr() } as u64;
    let context = unsafe { &*raw.cast::<libc::ucontext_t>() };
    let machine = &context.uc_mcontext;
    const START: usize = (core::mem::offset_of!(libc::mcontext_t, pstate) + 8).next_multiple_of(16);
    const _: () = assert!(core::mem::size_of::<libc::mcontext_t>() >= START + 4096);
    // 独立按 Linux UAPI esr_context 查记录，不调用本次被验证的 context parser。
    let records = unsafe { (machine as *const libc::mcontext_t).cast::<u8>().add(START) };
    let mut offset = 0;
    let mut esr = 0;
    let mut present = 0;
    while offset + 8 <= 4096 {
        let magic = unsafe { records.add(offset).cast::<u32>().read_unaligned() };
        let size = unsafe { records.add(offset + 4).cast::<u32>().read_unaligned() } as usize;
        if magic == 0 && size == 0 {
            break;
        }
        if size < 16 || !size.is_multiple_of(16) || size > 4096 - offset {
            unsafe { libc::_exit(94) };
        }
        if magic == 0x4553_5201 {
            if size != 16 || present != 0 {
                unsafe { libc::_exit(95) };
            }
            esr = unsafe { records.add(offset + 8).cast::<u64>().read_unaligned() };
            present = 1;
        }
        offset += size;
    }
    [
        MAGIC,
        signal as u64,
        code as u64,
        address,
        machine.pc,
        esr,
        present,
        machine.regs[1],
    ]
}

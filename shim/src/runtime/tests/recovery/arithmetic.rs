pub(super) fn native_alu(left: u64, right: u64, kind: u8) -> (u64, u64) {
    let result: u64;
    let flags: u64;
    unsafe {
        match kind {
            0 => {
                core::arch::asm!("adds {result}, {left}, {right}","mrs {flags}, nzcv",left=in(reg)left,right=in(reg)right,result=out(reg)result,flags=out(reg)flags,options(nomem,nostack))
            }
            1 => {
                core::arch::asm!("subs {result}, {left}, {right}","mrs {flags}, nzcv",left=in(reg)left,right=in(reg)right,result=out(reg)result,flags=out(reg)flags,options(nomem,nostack))
            }
            _ => {
                core::arch::asm!("eor {result}, {left}, {right}","tst {result}, {result}","mrs {flags}, nzcv",left=in(reg)left,right=in(reg)right,result=out(reg)result,flags=out(reg)flags,options(nomem,nostack))
            }
        }
    }
    (result, flags)
}

pub(super) fn rflags(left: u64, right: u64, kind: u8) -> (u64, u64) {
    let (result, nzcv) = native_alu(left, right, kind);
    let carry = if kind == 1 {
        u64::from(nzcv & (1 << 29) == 0)
    } else {
        (nzcv >> 29) & 1
    };
    let auxiliary = match kind {
        0 => u64::from((left & 15) + (right & 15) > 15),
        1 => u64::from((left & 15) < (right & 15)),
        _ => 0,
    };
    let flags = 0x202
        | carry
        | ((u64::from((result as u8).count_ones().is_multiple_of(2))) << 2)
        | (auxiliary << 4)
        | (((nzcv >> 30) & 1) << 6)
        | (((nzcv >> 31) & 1) << 7)
        | (((nzcv >> 28) & 1) << 11);
    (result, flags)
}

pub(super) fn native_alu32(left: u64, right: u64, kind: u8) -> (u64, u64) {
    let result: u64;
    let flags: u64;
    unsafe {
        match kind {
            0 => {
                core::arch::asm!("adds {result:w}, {left:w}, {right:w}","mrs {flags}, nzcv",left=in(reg)left,right=in(reg)right,result=out(reg)result,flags=out(reg)flags,options(nomem,nostack))
            }
            1 => {
                core::arch::asm!("subs {result:w}, {left:w}, {right:w}","mrs {flags}, nzcv",left=in(reg)left,right=in(reg)right,result=out(reg)result,flags=out(reg)flags,options(nomem,nostack))
            }
            _ => {
                core::arch::asm!("eor {result:w}, {left:w}, {right:w}","tst {result:w}, {result:w}","mrs {flags}, nzcv",left=in(reg)left,right=in(reg)right,result=out(reg)result,flags=out(reg)flags,options(nomem,nostack))
            }
        }
    }
    (result, flags)
}

pub(super) fn rflags32(left: u64, right: u64, kind: u8) -> (u64, u64) {
    let (result, flags) = native_alu32(left, right, kind);
    let (_, auxiliary) = rflags(u64::from(left as u32), u64::from(right as u32), kind);
    let carry = if kind == 1 {
        u64::from(flags & (1 << 29) == 0)
    } else {
        (flags >> 29) & 1
    };
    let status = 0x202
        | carry
        | (auxiliary & 0x14)
        | (((flags >> 30) & 1) << 6)
        | (((flags >> 31) & 1) << 7)
        | (((flags >> 28) & 1) << 11);
    (result, status)
}

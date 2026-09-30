//! run 激活期间的 verbatim 白名单。

/// run 激活期间允许原样穿过的指令白名单:仅从指令字解码,
/// 证明不读写 x16/x17/基址寄存器的常见整数指令。不在名单内的一律
/// flush,绝不猜测。
pub fn verbatim_run_safe(word: u32, base: u32) -> bool {
    let pinned = |r: u32| r == 16 || r == 17 || r == base;
    let rd = word & 31;
    let rn = (word >> 5) & 31;
    let rm = (word >> 16) & 31;
    if word == 0xd503_201f {
        return true; // nop
    }
    // movn/movz/movk(opc=01 保留除外):只写 Rd
    if (word & 0x1f80_0000) == 0x1280_0000 && (word & 0x6000_0000) != 0x2000_0000 {
        return !pinned(rd);
    }
    // add/sub 立即数(无 sp 的才会走到这里)
    if (word & 0x1f00_0000) == 0x1100_0000 {
        return !pinned(rd) && !pinned(rn);
    }
    // add/sub 移位寄存器
    if (word & 0x1f00_0000) == 0x0b00_0000 {
        return !pinned(rd) && !pinned(rn) && !pinned(rm);
    }
    // add/sub 扩展寄存器(无 sp 的才会走到这里)
    if (word & 0x1f20_0000) == 0x0b20_0000 {
        return !pinned(rd) && !pinned(rn) && !pinned(rm);
    }
    // 逻辑立即数
    if (word & 0x1f00_0000) == 0x1200_0000 {
        return !pinned(rd) && !pinned(rn);
    }
    // 逻辑移位寄存器
    if (word & 0x1f00_0000) == 0x0a00_0000 {
        return !pinned(rd) && !pinned(rn) && !pinned(rm);
    }
    // SIMD 三同族(add/sub/mul/cm* 等整数纯计算):操作数全是向量
    // 寄存器,结构上不可能触碰钉住的 x16/x17/base。
    if (word & 0x9e20_0000) == 0x0e20_0000 {
        return true;
    }
    // 位域(sbfm/ubfm/bfm)
    if (word & 0x1f80_0000) == 0x1300_0000 {
        return !pinned(rd) && !pinned(rn);
    }
    // 抽取(extr/ror)
    if (word & 0x1f80_0000) == 0x1380_0000 {
        return !pinned(rd) && !pinned(rn) && !pinned(rm);
    }
    // 乘加/乘减:Rd, Rn, Rm, Ra
    if (word & 0x1f00_0000) == 0x1b00_0000 {
        let ra = (word >> 10) & 31;
        return !pinned(rd) && !pinned(rn) && !pinned(rm) && !pinned(ra);
    }
    // 数据处理两源(lslv/lsrv/asrv/rorv/udiv/sdiv/...)
    if (word & 0x1fe0_0000) == 0x1ac0_0000 {
        return !pinned(rd) && !pinned(rn) && !pinned(rm);
    }
    // 数据处理单源(rbit/rev/clz/cls)
    if (word & 0x1fe0_0000) == 0x5ac0_0000 {
        return !pinned(rd) && !pinned(rn);
    }
    false
}

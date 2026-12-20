//! 让 A64 区域没有空闲载体：保留寄存器不驻留，展开字数由测试固定。

/// 追加读遍全部普通 GPR、只写 XZR 的指令，不改变任何架构状态。
pub fn occupy_all_gprs(words: &mut Vec<u32>) {
    let registers: Vec<u32> = (0..16).chain(19..27).chain([29, 30]).collect();
    for pair in registers.chunks(2) {
        words.push(0x8b00_001f | (pair[1] << 16) | (pair[0] << 5)); // add xzr, xn, xm
    }
}

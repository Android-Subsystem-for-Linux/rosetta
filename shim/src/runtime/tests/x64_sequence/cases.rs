//! 覆盖每个带精确恢复记录的 x64 指令族；寄存器与内存形式分别列出。
//! 纯数据表：每项只有编码、前缀要改写的寄存器和少量初值。

const RAX: u8 = 0;
const RCX: u8 = 1;
const RDX: u8 = 2;
const RBX: u8 = 3;
const RSI: u8 = 6;
const RDI: u8 = 7;
/// 大增量，使值寄存器的高低位都变化。
const WIDE: u8 = 8;
/// 小增量 8，使指针与计数仍落在测试窗口内。
const SMALL: u8 = 9;

pub(super) struct Case {
    pub name: &'static str,
    pub bytes: &'static [u8],
    /// 前缀执行 `ADD register, delta`，保证被测指令的输入不等于片段入口值。
    pub touch: &'static [(u8, u8)],
    pub setup: &'static [(u8, u64)],
    pub data: u64,
    /// REP：迭代之间被打断时 PC 仍是本指令，RCX 与指针已推进。
    pub repeat: bool,
}

const fn case(name: &'static str, bytes: &'static [u8], touch: &'static [(u8, u8)]) -> Case {
    Case {
        name,
        bytes,
        touch,
        setup: &[],
        data: 0x8765_4321_0fed_cba9,
        repeat: false,
    }
}

const fn with(mut case: Case, setup: &'static [(u8, u64)], data: u64) -> Case {
    case.setup = setup;
    case.data = data;
    case
}

const fn repeat(mut case: Case) -> Case {
    case.repeat = true;
    case
}

const VALUE: &[(u8, u8)] = &[(RCX, WIDE)];
const PAIR: &[(u8, u8)] = &[(RCX, WIDE), (RDX, WIDE)];
const OFFSET: &[(u8, u8)] = &[(RDX, SMALL)];
const SHIFTED: &[(u8, u8)] = &[(RDX, WIDE), (RCX, SMALL)];
const PRODUCT: &[(u8, u8)] = &[(RAX, WIDE), (RCX, WIDE), (RDX, WIDE)];
const WIDE_ACCUMULATOR: &[(u8, u8)] = &[(RAX, WIDE), (RDX, WIDE)];
const THREE: &[(u8, u8)] = &[(RCX, WIDE), (RDX, WIDE), (RAX, WIDE)];
const COMPARE: &[(u8, u8)] = &[(RAX, SMALL), (RCX, WIDE)];
const DOUBLE: &[(u8, u8)] = &[(RAX, SMALL), (RDX, WIDE), (RCX, WIDE)];
const COPY: &[(u8, u8)] = &[(RSI, SMALL), (RDI, SMALL)];
const REPEAT: &[(u8, u8)] = &[(RSI, SMALL), (RDI, SMALL), (RCX, SMALL)];
const SCAN: &[(u8, u8)] = &[(RDI, SMALL), (RCX, SMALL), (RAX, WIDE)];

pub(super) const CASES: &[Case] = &[
    case("add-register", &[0x83, 0xc1, 0x05], VALUE),
    case(
        "add-immediate64",
        &[0x48, 0x81, 0xc1, 0x78, 0x56, 0x34, 0x12],
        VALUE,
    ),
    case("sub-negative64", &[0x48, 0x83, 0xe9, 0xff], VALUE),
    case("add-high-alias", &[0x00, 0xe0], &[(RAX, WIDE)]),
    case("sub-high-alias", &[0x28, 0xe4], &[(RAX, WIDE)]),
    case("mov-load", &[0x8b, 0x0b], VALUE),
    case("add-load", &[0x03, 0x0b], VALUE),
    case("add-store", &[0x01, 0x0b], VALUE),
    case("sub-load", &[0x2b, 0x0b], VALUE),
    case("cmp-load", &[0x3b, 0x0b], VALUE),
    case("and-store", &[0x21, 0x0b], VALUE),
    case("or-load", &[0x0b, 0x0b], VALUE),
    case("xor-store", &[0x31, 0x0b], VALUE),
    case("test-memory", &[0x85, 0x0b], VALUE),
    with(
        case(
            "add-store-cross-page",
            &[0x48, 0x01, 0x0b],
            &[(RCX, WIDE), (RBX, SMALL)],
        ),
        &[(RBX, 0x7000 - 11)],
        0x8000_0000_dead_beef,
    ),
    case("mov-store", &[0x89, 0x0b], VALUE),
    case("push", &[0x51], VALUE),
    case("pop-memory", &[0x8f, 0x03], VALUE),
    case("cmovb-memory", &[0x0f, 0x42, 0x0b], VALUE),
    case("setb", &[0x0f, 0x92, 0xc1], VALUE),
    case(
        "bt-register",
        &[0x0f, 0xa3, 0xd1],
        &[(RCX, WIDE), (RDX, SMALL)],
    ),
    case("bt-memory", &[0x0f, 0xa3, 0x13], OFFSET),
    case(
        "bts-register",
        &[0x0f, 0xab, 0xd1],
        &[(RCX, WIDE), (RDX, SMALL)],
    ),
    case("bts-memory", &[0x0f, 0xab, 0x13], OFFSET),
    case("lock-bts-memory", &[0xf0, 0x0f, 0xab, 0x13], OFFSET),
    case("btr-immediate-memory", &[0x0f, 0xba, 0x33, 0x05], VALUE),
    case("adc-load", &[0x13, 0x0b], VALUE),
    case("adc-store", &[0x11, 0x0b], VALUE),
    case("sbb-register", &[0x19, 0xd1], PAIR),
    case("shl-register", &[0xc1, 0xe1, 0x03], VALUE),
    case("shr-memory", &[0xc1, 0x2b, 0x03], VALUE),
    case("sar-cl", &[0xd3, 0xfa], SHIFTED),
    case("rol-register", &[0xc1, 0xc2, 0x05], &[(RDX, WIDE)]),
    case("rcr-memory", &[0xd1, 0x1b], VALUE),
    case("rcl-cl", &[0xd3, 0xd2], SHIFTED),
    case("shld-register", &[0x0f, 0xa4, 0xd1, 0x03], PAIR),
    case("shrd-memory-cl", &[0x0f, 0xad, 0x13], SHIFTED),
    case("inc-register", &[0xff, 0xc1], VALUE),
    case("dec-memory", &[0xff, 0x0b], VALUE),
    case("neg-register", &[0xf7, 0xd9], VALUE),
    case("not-memory", &[0xf7, 0x13], VALUE),
    case("mul-register", &[0xf7, 0xe1], PRODUCT),
    case("mul-byte", &[0xf6, 0xe1], &[(RAX, WIDE), (RCX, WIDE)]),
    case("imul-three", &[0x6b, 0xca, 0x07], PAIR),
    case("imul-memory-64", &[0x48, 0xf7, 0x2b], WIDE_ACCUMULATOR),
    with(
        case("div-register", &[0xf7, 0xf1], &[(RAX, WIDE)]),
        &[(RCX, 7), (RDX, 0)],
        0,
    ),
    with(
        case("idiv-memory", &[0xf7, 0x3b], &[(RAX, SMALL)]),
        &[(RDX, 0)],
        0x1000,
    ),
    case("cdq", &[0x99], WIDE_ACCUMULATOR),
    case("cqo", &[0x48, 0x99], WIDE_ACCUMULATOR),
    case("bsf-register", &[0x0f, 0xbc, 0xca], PAIR),
    with(
        case("bsf-zero-source", &[0x0f, 0xbc, 0xca], VALUE),
        &[(RDX, 0)],
        0,
    ),
    case("bsr-memory", &[0x0f, 0xbd, 0x0b], VALUE),
    case("tzcnt", &[0xf3, 0x0f, 0xbc, 0xca], PAIR),
    case("lzcnt", &[0xf3, 0x0f, 0xbd, 0xca], PAIR),
    case("popcnt", &[0xf3, 0x0f, 0xb8, 0xca], PAIR),
    case("andn", &[0xc4, 0xe2, 0x68, 0xf2, 0xc8], THREE),
    case("blsr", &[0xc4, 0xe2, 0x70, 0xf3, 0xca], PAIR),
    case("blsi-memory", &[0xc4, 0xe2, 0x70, 0xf3, 0x1b], VALUE),
    case("shlx", &[0xc4, 0xe2, 0x79, 0xf7, 0xca], THREE),
    case("rorx", &[0xc4, 0xe3, 0x7b, 0xf0, 0xca, 0x05], PAIR),
    case(
        "mulx",
        &[0xc4, 0xe2, 0x7b, 0xf6, 0xcf],
        &[(RDX, WIDE), (RDI, WIDE), (RCX, WIDE), (RAX, WIDE)],
    ),
    case("pdep", &[0xc4, 0xe2, 0x6b, 0xf5, 0xc8], THREE),
    case("pext-memory", &[0xc4, 0xe2, 0x6a, 0xf5, 0x0b], PAIR),
    case("bswap", &[0x0f, 0xc9], VALUE),
    case("bswap-64", &[0x48, 0x0f, 0xc9], VALUE),
    case("movbe-load", &[0x0f, 0x38, 0xf0, 0x0b], VALUE),
    case("movbe-store", &[0x0f, 0x38, 0xf1, 0x0b], VALUE),
    case("xadd-register", &[0x0f, 0xc1, 0xd1], PAIR),
    case("xadd-memory", &[0x0f, 0xc1, 0x0b], VALUE),
    case("lock-xadd", &[0xf0, 0x0f, 0xc1, 0x0b], VALUE),
    with(
        case("lock-xadd-unaligned", &[0xf0, 0x0f, 0xc1, 0x0b], VALUE),
        &[(RBX, super::DATA + 1)],
        0x8765_4321_0fed_cba9,
    ),
    case("cmpxchg-mismatch", &[0x0f, 0xb1, 0x0b], COMPARE),
    with(
        case("lock-cmpxchg-match", &[0xf0, 0x0f, 0xb1, 0x0b], COMPARE),
        &[],
        0xdead_bef7,
    ),
    case("xchg-memory", &[0x87, 0x0b], VALUE),
    case("xchg-register", &[0x87, 0xd1], PAIR),
    case("lock-add", &[0xf0, 0x01, 0x0b], VALUE),
    case("lock-sub-immediate", &[0xf0, 0x83, 0x2b, 0x05], VALUE),
    case("lock-adc", &[0xf0, 0x11, 0x0b], VALUE),
    case("lock-sbb-byte", &[0xf0, 0x80, 0x1b, 0x03], VALUE),
    case("lock-inc", &[0xf0, 0xff, 0x03], VALUE),
    case("lock-dec-byte", &[0xf0, 0xfe, 0x0b], VALUE),
    case("lock-neg", &[0xf0, 0xf7, 0x1b], VALUE),
    case("lock-not", &[0xf0, 0xf7, 0x13], VALUE),
    case("cmpxchg8b", &[0x0f, 0xc7, 0x0b], DOUBLE),
    case("lock-cmpxchg16b", &[0xf0, 0x48, 0x0f, 0xc7, 0x0b], DOUBLE),
    with(
        case("wide-bts", &[0xf0, 0x0f, 0xab, 0x13], OFFSET),
        &[(RBX, super::DATA + 1)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("wide-cmpxchg", &[0xf0, 0x0f, 0xb1, 0x0b], COMPARE),
        &[(RBX, super::DATA + 1)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("wide-xchg", &[0x87, 0x0b], VALUE),
        &[(RBX, super::DATA + 1)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("wide-add", &[0xf0, 0x01, 0x0b], VALUE),
        &[(RBX, super::DATA + 1)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("wide-adc", &[0xf0, 0x11, 0x0b], VALUE),
        &[(RBX, super::DATA + 1)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("wide-inc", &[0xf0, 0xff, 0x03], VALUE),
        &[(RBX, super::DATA + 1)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("wide-neg", &[0xf0, 0xf7, 0x1b], VALUE),
        &[(RBX, super::DATA + 1)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("wide-not", &[0xf0, 0xf7, 0x13], VALUE),
        &[(RBX, super::DATA + 1)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("wide-cmpxchg8b", &[0xf0, 0x0f, 0xc7, 0x0b], DOUBLE),
        &[(RBX, super::DATA + 1)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("split-xadd", &[0xf0, 0x0f, 0xc1, 0x0b], VALUE),
        &[(RBX, super::DATA + 15)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("split-cmpxchg", &[0xf0, 0x0f, 0xb1, 0x0b], COMPARE),
        &[(RBX, super::DATA + 15)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("split-xchg", &[0x87, 0x0b], VALUE),
        &[(RBX, super::DATA + 15)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("split-add", &[0xf0, 0x01, 0x0b], VALUE),
        &[(RBX, super::DATA + 15)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("split-adc", &[0xf0, 0x11, 0x0b], VALUE),
        &[(RBX, super::DATA + 15)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("split-inc", &[0xf0, 0xff, 0x03], VALUE),
        &[(RBX, super::DATA + 15)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("split-neg", &[0xf0, 0xf7, 0x1b], VALUE),
        &[(RBX, super::DATA + 15)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("split-not", &[0xf0, 0xf7, 0x13], VALUE),
        &[(RBX, super::DATA + 15)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("split-bts", &[0xf0, 0x0f, 0xab, 0x13], OFFSET),
        &[(RBX, super::DATA + 15)],
        0x8765_4321_0fed_cba9,
    ),
    with(
        case("split-cmpxchg8b", &[0xf0, 0x0f, 0xc7, 0x0b], DOUBLE),
        &[(RBX, super::DATA + 15)],
        0x8765_4321_0fed_cba9,
    ),
    case("movsd", &[0xa5], COPY),
    repeat(case("rep-movsb", &[0xf3, 0xa4], REPEAT)),
    repeat(case(
        "rep-stosd",
        &[0xf3, 0xab],
        &[(RDI, SMALL), (RCX, SMALL)],
    )),
    repeat(case(
        "rep-lodsw",
        &[0xf3, 0x66, 0xad],
        &[(RSI, SMALL), (RCX, SMALL)],
    )),
    case("stosq", &[0x48, 0xab], &[(RDI, SMALL), (RAX, WIDE)]),
    case("lodsb", &[0xac], &[(RSI, SMALL)]),
    case("cmpsb", &[0xa6], COPY),
    repeat(case("repe-cmpsb", &[0xf3, 0xa6], REPEAT)),
    repeat(with(
        case("repe-cmpsb-equal", &[0xf3, 0xa6], REPEAT),
        &[(RDI, super::DATA - 8)],
        0x8765_4321_0fed_cba9,
    )),
    repeat(case("repne-scasb", &[0xf2, 0xae], SCAN)),
    case("std", &[0xfd], VALUE),
    case("cld", &[0xfc], VALUE),
];

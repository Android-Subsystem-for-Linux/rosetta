//! x64 基址影子：访存经 x29/x30 中的“窗口基址 + guest 基址”寻址，结果、写入与
//! 任意原生字被打断后的续跑都与不使用影子相同；影子可能过期的产物整体不用影子。
use super::x64_fixture::Fixture;
use super::*;

const PC: u64 = 0x5000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 64 * 1024;
const BASE: u64 = 0x1000;

fn words(artifact: &Artifact) -> Vec<u32> {
    artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect()
}

/// 以 x29/x30 为 Rn 的访存字数。
fn shadow_accesses(artifact: &Artifact) -> usize {
    words(artifact)
        .into_iter()
        .filter(|word| word & 0x0a00_0000 == 0x0800_0000 && matches!((word >> 5) & 31, 29 | 30))
        .count()
}

/// `ADD Xshadow, X27, Xbase`。
fn load(register: u32, base: u32) -> u32 {
    0x8b00_0000 | (base << 16) | (27 << 5) | register
}

#[test]
fn a_loop_reloads_the_shadow_after_its_base_advances() {
    let bytes = [
        0x8b, 0x43, 0x08, // mov eax,[rbx+8]
        0x03, 0x43, 0x10, // add eax,[rbx+0x10]
        0x89, 0x43, 0x18, // mov [rbx+0x18],eax
        0x48, 0x83, 0xc3, 0x20, // add rbx,0x20
        0x83, 0xe9, 0x01, // sub ecx,1
        0x75, 0xee, // jne PC
    ];
    let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
    // 每次迭代开头基址都可能刚被推进：装入一次，三次访存都经影子。
    assert!(words(&artifact).iter().any(|&word| word == load(29, 3)));
    assert_eq!(shadow_accesses(&artifact), 3);
    let prepare = |fixture: &mut Fixture, state: &mut Frame| {
        for iteration in 0..4 {
            let row = BASE + 0x20 * iteration;
            fixture.write(row + 8, 10 * iteration + 1);
            fixture.write(row + 0x10, 100 * iteration + 2);
        }
        state.gpr[3] = BASE;
        state.gpr[1] = 4;
    };
    let mut fixture = Fixture::new(CAPACITY);
    let mut state = fixture.state(PC, STACK);
    prepare(&mut fixture, &mut state);
    let code = fixture.publish(artifact);
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!((state.gpr[3], state.gpr[1]), (BASE + 0x80, 0));
    for iteration in 0..4 {
        let sum = fixture.read(BASE + 0x20 * iteration + 0x18) as u32;
        assert_eq!(u64::from(sum), 110 * iteration + 3, "iteration {iteration}");
    }
    drop(fixture);
    Fixture::every_word_resumes(CAPACITY, PC, STACK, &bytes, prepare);
}

#[test]
fn indexed_accesses_fold_the_shadow_index_and_displacement() {
    let bytes = [
        0x8b, 0x44, 0xb3, 0x40, // mov eax,[rbx+rsi*4+0x40]
        0x89, 0x44, 0xb3, 0x80, // mov [rbx+rsi*4-0x80],eax
        0x0f, 0xb7, 0x54, 0x7b, 0xf8, // movzx edx,word [rbx+rdi*2-8]
    ];
    let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
    let words = words(&artifact);
    // 只装入一次影子，不再为 RBX 做窗口加法。
    assert_eq!(words.iter().filter(|&&word| word == load(29, 3)).count(), 1);
    assert!(!words.contains(&(0x8b00_0000 | (3 << 16) | (27 << 5) | 16)));
    let base = BASE + 0x200;
    let prepare = |fixture: &mut Fixture, state: &mut Frame| {
        fixture.write(base + 12 + 0x40, 0x1122_3344);
        fixture.write(base + 10 - 8, 0xbeef);
        state.gpr[3] = base;
        state.gpr[6] = 3;
        state.gpr[7] = 5;
    };
    let mut fixture = Fixture::new(CAPACITY);
    let mut state = fixture.state(PC, STACK);
    prepare(&mut fixture, &mut state);
    let code = fixture.publish(artifact);
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!((state.gpr[0], state.gpr[2]), (0x1122_3344, 0xbeef));
    assert_eq!(fixture.read(base + 12 - 0x80) as u32, 0x1122_3344);
    drop(fixture);
    Fixture::every_word_resumes(CAPACITY, PC, STACK, &bytes, prepare);
}

#[test]
fn an_unreported_base_write_drops_the_shadows_of_the_whole_artifact() {
    let bytes = [
        0x8b, 0x48, 0x08, // mov ecx,[rax+8]
        0xdf, 0xe0, // fnstsw ax：规划不知道它写 RAX
        0x8b, 0x50, 0x08, // mov edx,[rax+8]
    ];
    let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
    assert_eq!(shadow_accesses(&artifact), 0);
    let mut fixture = Fixture::new(CAPACITY);
    let mut state = fixture.state(PC, STACK);
    fixture.write(BASE + 8, 0x55);
    state.gpr[0] = BASE;
    let code = fixture.publish(artifact);
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[1], 0x55);
    // 第二次读取使用 FNSTSW 之后的 RAX。
    assert_eq!(state.gpr[2], fixture.read(state.gpr[0] + 8) as u32 as u64);
}

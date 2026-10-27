mod native;
pub(in crate::runtime) mod observation;
mod segments;

use super::*;
use crate::target::{A64Features, X64AddressWidth};

fn source_thread() -> crate::runtime::ExecutionThread {
    let mut mask = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut mask) },
        0
    );
    for signal in [libc::SIGSEGV, libc::SIGBUS] {
        assert_eq!(unsafe { libc::sigismember(&mask, signal) }, 0);
    }
    crate::runtime::ExecutionThread::new().unwrap()
}

#[test]
fn reuse_requires_the_actual_source_bytes_and_pc() {
    let _execution = source_thread();
    let space = segments::space(&[0x1000, 0x2000]);
    segments::words(&space, 0x1ffc, &[0xd503_201f, 0xd503_201f]);
    let control = crate::runtime::RunControl::default();
    let features = A64Features::new(false, false);
    let mut code = Code::new(Target::new(features, features).unwrap(), Code::ARENA_BYTES).unwrap();
    let nop = 0xd503_201fu32.to_le_bytes();
    let source = Source::new(Isa::A64, 0x1ffc, nop.as_slice()).unwrap();
    let original = code
        .publish(Block::linear(source.clone(), features).unwrap())
        .unwrap();
    assert!(Arc::ptr_eq(
        &original,
        &code
            .publish(Block::linear(source, features).unwrap())
            .unwrap()
    ));
    let elsewhere = code
        .publish(
            Block::linear(
                Source::new(Isa::A64, 0x2000, nop.as_slice()).unwrap(),
                features,
            )
            .unwrap(),
        )
        .unwrap();
    assert!(!Arc::ptr_eq(&original, &elsewhere));
    let add = 0x9100_0400u32.to_le_bytes();
    let remaining = code.arena.remaining();
    let epoch = code.native_cache().publication_epoch();
    let replacement = Block::linear(
        Source::new(Isa::A64, 0x1ffc, add.as_slice()).unwrap(),
        features,
    )
    .unwrap();
    assert_eq!(
        code.publish(replacement).err().unwrap().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert!(Arc::ptr_eq(&original, &code.get(0x1ffc, Isa::A64).unwrap()));
    assert_eq!(code.arena.remaining(), remaining);
    assert_eq!(code.native_cache().publication_epoch(), epoch);

    // 真实暂停权已排空执行许可，再改来源/退休；不能在 reader 中替换 owner。
    let pause = control.suspend(|| Ok(())).unwrap();
    segments::words(&space, 0x1ffc, &[0x9100_0400]);
    unsafe { code.refresh(0x1ffc, Isa::A64, &space) };
    assert!(code.get(0x1ffc, Isa::A64).is_none());
    pause.resume().unwrap();
    let changed = code
        .publish(
            Block::linear(
                Source::new(Isa::A64, 0x1ffc, add.as_slice()).unwrap(),
                features,
            )
            .unwrap(),
        )
        .unwrap();
    assert!(!Arc::ptr_eq(&original, &changed));
    assert!(Arc::ptr_eq(&changed, &code.get(0x1ffc, Isa::A64).unwrap()));
    assert_eq!(original.artifact().source().segments()[0].bytes(), nop);
    assert_eq!(changed.artifact().source().segments()[0].bytes(), add);
    let pause = control.suspend(|| Ok(())).unwrap();
    segments::words(&space, 0x1ffc, &[0xd503_201f]);
    unsafe { code.refresh(0x1ffc, Isa::A64, &space) };
    assert!(code.get(0x1ffc, Isa::A64).is_none());
    pause.resume().unwrap();
    let crossing = Source::new(Isa::A64, 0x1ffc, [nop, nop].concat()).unwrap();
    let crossing = code
        .publish(Block::linear(crossing, features).unwrap())
        .unwrap();
    assert_eq!(crossing.artifact().source().end(), 0x2004);
    assert_eq!(
        crossing.artifact().source().segments()[0].bytes(),
        [nop, nop].concat()
    );
}

#[test]
fn entry_in_the_middle_is_the_cache_key() {
    let features = A64Features::new(false, false);
    let mut code = Code::new(Target::new(features, features).unwrap(), Code::ARENA_BYTES).unwrap();
    // Entry LDAXR at +8, followed by a direct backward branch to RET at +0.
    let words = [0xd65f_03c0u32, 0xd503_201f, 0x885f_fc03, 0x17ff_fffd];
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let crate::frontend::Scan::Complete(block) = Block::scan(
        0x1008,
        Source::new(Isa::A64, 0x1000, bytes).unwrap(),
        features,
    )
    .unwrap() else {
        panic!("the provided source covers its backward branch");
    };
    let executable = code.publish(block).unwrap();
    assert_eq!(executable.artifact().source().start(), 0x1000);
    assert_eq!(executable.artifact().entry(), 0x1008);
    assert!(code.get(0x1000, Isa::A64).is_none());
    assert!(Arc::ptr_eq(
        &executable,
        &code.get(0x1008, Isa::A64).unwrap()
    ));
}

#[test]
fn the_same_pc_has_distinct_isa_owners() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let mut code = Code::new(target, Code::ARENA_BYTES).unwrap();
    let a64 = code
        .publish(
            Block::linear(
                Source::new(Isa::A64, 0x1000, 0xd503_201fu32.to_le_bytes().as_slice()).unwrap(),
                features,
            )
            .unwrap(),
        )
        .unwrap();
    let x64 = code
        .publish(
            Block::linear(
                Source::new(Isa::X64, 0x1000, [0x90].as_slice()).unwrap(),
                features,
            )
            .unwrap(),
        )
        .unwrap();
    assert!(!Arc::ptr_eq(&a64, &x64));
    assert!(Arc::ptr_eq(&a64, &code.get(0x1000, Isa::A64).unwrap()));
    assert!(Arc::ptr_eq(&x64, &code.get(0x1000, Isa::X64).unwrap()));
}

#[test]
fn partial_source_keeps_missing_edges_in_the_published_artifact() {
    let features = A64Features::new(false, false);
    let mut code = Code::new(Target::new(features, features).unwrap(), Code::ARENA_BYTES).unwrap();
    let block = Block::partial(
        0x1ffc,
        Source::new(Isa::A64, 0x1ffc, 0x885f_fc03u32.to_le_bytes().as_slice()).unwrap(),
        features,
    )
    .unwrap();
    let executable = code.publish(block).unwrap();
    assert_eq!(executable.artifact().deferred(), [0x2000]);
    assert!(Arc::ptr_eq(
        &executable,
        &code.get(0x1ffc, Isa::A64).unwrap()
    ));
}

#[test]
fn a_full_arena_is_flushed_back_to_the_resident_fetch_probe() {
    let _execution = source_thread();
    let features = A64Features::new(false, false);
    // One page: the resident fetch probe plus a few small blocks.
    let mut code = Code::new(Target::new(features, features).unwrap(), 4096).unwrap();
    assert!(code.is_empty());
    let fetch = code.fetch();
    let mut published = 0u64;
    let full = loop {
        let pc = 0x1000 + published * 4;
        let source = Source::new(Isa::A64, pc, 0xd503_201fu32.to_le_bytes().as_slice()).unwrap();
        match code.publish(Block::linear(source, features).unwrap()) {
            Ok(_) => published += 1,
            Err(error) => break error,
        }
    };
    assert_eq!(full.kind(), std::io::ErrorKind::OutOfMemory);
    assert!(published > 0 && !code.is_empty());
    unsafe { code.flush() };
    assert!(code.is_empty());
    assert!(code.get(0x1000, Isa::A64).is_none());
    assert!(
        Arc::ptr_eq(&fetch, &code.fetch()),
        "the probe stays resident"
    );
    let source = Source::new(Isa::A64, 0x1000, 0xd503_201fu32.to_le_bytes().as_slice()).unwrap();
    code.publish(Block::linear(source, features).unwrap())
        .unwrap();
}

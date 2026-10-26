use super::*;
use crate::{
    backend::Compiler,
    frontend::{Block, Scan},
    ir::ExitKind,
    runtime::{Arena, ExecutionThread, Stop},
    source::{Isa, Source},
    state::Frame,
    target::{A64Features, Target, X64AddressWidth},
};

#[test]
fn x64_page_tail_fetch_keeps_real_bytes_at_unmapped_nonexecute_and_eof_edges() {
    for kind in [Edge::Unmapped, Edge::Nonexecute, Edge::EndOfFile] {
        for bytes in [&[0x90][..], &[0x48, 0xb8, 1]] {
            let mut space = Fixture::x64_edge(kind);
            let base = space.window_base().unwrap();
            let entry = PAGE - bytes.len() as u64;
            for (offset, byte) in bytes.iter().enumerate() {
                Fixture::store(base + entry + offset as u64, *byte);
            }
            // SAFETY: 没有执行者，映射已建立；只把已写入的第一页改为guest RX。
            unsafe { space.protect(0, PAGE, RX) }.unwrap();
            let snapshot = space.read_code(entry, 15).unwrap();
            assert_eq!(snapshot, bytes, "{kind:?}");
            let source = Source::new(Isa::X64, entry, snapshot).unwrap();
            let result = Block::scan(entry, source, A64Features::new(false, false)).unwrap();
            if bytes.len() == 1 {
                let Scan::Complete(block) = result else {
                    panic!("page-tail NOP is complete");
                };
                Fixture::execute_x64_block(&space, block, None);
            } else {
                assert!(matches!(result, Scan::More { pc } if pc == PAGE));
            }
        }
    }
}

#[test]
fn x64_instruction_crosses_two_actual_executable_pages_at_each_split() {
    let bytes = [0x48, 0xb8, 1, 2, 3, 4, 5, 6, 7, 8];
    for prefix in 1..bytes.len() {
        let mut space = Fixture::empty();
        Fixture::anonymous(&mut space, 0, 2 * PAGE, RW);
        let base = space.window_base().unwrap();
        let entry = PAGE - prefix as u64;
        for (offset, byte) in bytes.iter().enumerate() {
            Fixture::store(base + entry + offset as u64, *byte);
        }
        // SAFETY: 没有执行者，完整两页映射已写入，改变guest权限后由标准read_code取快照。
        unsafe { space.protect(0, 2 * PAGE, RX) }.unwrap();
        let source = Source::from_segments(
            Isa::X64,
            vec![
                (entry, space.read_code(entry, prefix).unwrap().into()),
                (
                    PAGE,
                    space.read_code(PAGE, bytes.len() - prefix).unwrap().into(),
                ),
            ],
        )
        .unwrap();
        let Scan::Complete(block) =
            Block::scan(entry, source, A64Features::new(false, false)).unwrap()
        else {
            panic!("complete actual instruction");
        };
        Fixture::execute_x64_block(&space, block, Some(0x0807_0605_0403_0201));
    }
}

#[derive(Clone, Copy, Debug)]
enum Edge {
    Unmapped,
    Nonexecute,
    EndOfFile,
}

impl Fixture {
    fn x64_edge(kind: Edge) -> AddressSpace {
        if matches!(kind, Edge::EndOfFile) {
            let file = Self::opened(1, &[rustix::fs::OFlags::RDWR]).pop().unwrap();
            let mut space = Self::space(Self::table(file));
            // SAFETY: 新地址空间无执行者；第二页真实映射超过文件EOF，仅由内核有界读取。
            unsafe {
                space.map(Self::arguments(
                    0,
                    2 * PAGE,
                    RW | libc::PROT_EXEC,
                    PRIVATE,
                    0,
                ))
            }
            .unwrap();
            return space;
        }
        let mut space = Self::empty();
        Self::anonymous(&mut space, 0, PAGE, RW);
        if matches!(kind, Edge::Nonexecute) {
            Self::anonymous(&mut space, PAGE, PAGE, libc::PROT_READ);
        }
        space
    }

    fn execute_x64_block(space: &AddressSpace, block: Block, rax: Option<u64>) {
        let target = Target::new(
            A64Features::new(false, false),
            A64Features::new(false, false),
        )
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
        let end = block.source().end();
        let entry = block.entry();
        let artifact = Compiler::compile_block(block, target).unwrap();
        crate::runtime::tests::capture(&artifact);
        let mut arena = Arena::new(65536).unwrap();
        let code = arena.publish(Arc::new(artifact)).unwrap();
        let mut thread = ExecutionThread::new().unwrap();
        let mut state = Frame::new(Isa::X64);
        state.pc = entry;
        state.flags = 0x202;
        state.window_base = space.window_base().unwrap();
        let mut expected = state.clone();
        if let Some(rax) = rax {
            expected.gpr[0] = rax;
        }
        expected.pc = end;
        // SAFETY: 代码仅有NOP或MOV立即数；AddressSpace和所有映射保持存活且不变化。
        assert_eq!(
            unsafe { thread.run(&code, &mut state, space.window_base().unwrap()) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, expected);
    }
}

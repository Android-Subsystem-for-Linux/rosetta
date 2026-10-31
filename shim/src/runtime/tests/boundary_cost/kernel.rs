//! Native C ABI 的入口/返回在 source 外，算法区字节直接交给新编译器。

use super::*;

core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".global shim_test_boundary_nop",
    ".hidden shim_test_boundary_nop",
    ".type shim_test_boundary_nop,%function",
    "shim_test_boundary_nop:",
    "hint #38",
    ".global shim_test_boundary_nop_source",
    ".hidden shim_test_boundary_nop_source",
    "shim_test_boundary_nop_source:",
    "nop",
    ".global shim_test_boundary_nop_end",
    ".hidden shim_test_boundary_nop_end",
    "shim_test_boundary_nop_end:",
    "ret",
    ".size shim_test_boundary_nop,.-shim_test_boundary_nop",
    ".p2align 4",
    ".global shim_test_boundary_loop",
    ".hidden shim_test_boundary_loop",
    ".type shim_test_boundary_loop,%function",
    "shim_test_boundary_loop:",
    "hint #38",
    ".global shim_test_boundary_loop_source",
    ".hidden shim_test_boundary_loop_source",
    "shim_test_boundary_loop_source:",
    "1: add x0,x0,#1",
    "subs x1,x1,#1",
    "b.ne 1b",
    ".global shim_test_boundary_loop_end",
    ".hidden shim_test_boundary_loop_end",
    "shim_test_boundary_loop_end:",
    "ret",
    ".size shim_test_boundary_loop,.-shim_test_boundary_loop",
);

unsafe extern "C" {
    fn shim_test_boundary_nop(value: u64, count: u64) -> u64;
    fn shim_test_boundary_nop_source();
    fn shim_test_boundary_nop_end();
    fn shim_test_boundary_loop(value: u64, count: u64) -> u64;
    fn shim_test_boundary_loop_source();
    fn shim_test_boundary_loop_end();
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime::tests) enum Kernel {
    Nop,
    Loop,
}

impl Kernel {
    pub(in crate::runtime::tests) fn function(self) -> unsafe extern "C" fn(u64, u64) -> u64 {
        match self {
            Self::Nop => shim_test_boundary_nop,
            Self::Loop => shim_test_boundary_loop,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Nop => "nop",
            Self::Loop => "add_sub_branch",
        }
    }

    fn native_source(self) -> &'static [u8] {
        let (start, end): (unsafe extern "C" fn(), unsafe extern "C" fn()) = match self {
            Self::Nop => (shim_test_boundary_nop_source, shim_test_boundary_nop_end),
            Self::Loop => (shim_test_boundary_loop_source, shim_test_boundary_loop_end),
        };
        let start = start as *const () as usize;
        let end = end as *const () as usize;
        let expected: &[u32] = match self {
            Self::Nop => &[0xd503_201f],
            Self::Loop => &[0x9100_0400, 0xf100_0421, 0x54ff_ffc1],
        };
        let length = end
            .checked_sub(start)
            .expect("ordered native source labels");
        assert_eq!(length, expected.len() * 4);
        // SAFETY: 链接器符号包围常驻汇编函数体，长度在此与独立编码逐条核对。
        let bytes = unsafe { std::slice::from_raw_parts(start as *const u8, length) };
        let words: Vec<_> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        assert_eq!(words, expected);
        assert_eq!(bytes.len(), expected.len() * 4);
        bytes
    }

    pub(in crate::runtime::tests) fn publish(
        self,
        isa: Isa,
        arena: &mut Arena,
        directory: &std::path::Path,
    ) -> Arc<Executable> {
        let bytes = self.native_source();
        let start = bytes.as_ptr() as usize;
        let end = start + bytes.len();
        let guest_bytes = match (isa, self) {
            (Isa::A64, _) => bytes,
            (Isa::X64, Self::Nop) => &[0x90],
            (Isa::X64, Self::Loop) => &[0x48, 0x83, 0xc0, 1, 0x48, 0x83, 0xe9, 1, 0x75, 0xf6],
        };
        let source = Source::new(isa, 0x1000, guest_bytes).unwrap();
        let artifact = if isa == Isa::X64 {
            let crate::frontend::Scan::Complete(block) =
                crate::frontend::Block::scan(0x1000, source, target().guest_a64()).unwrap()
            else {
                panic!("complete x64 loop");
            };
            Compiler::compile_block(block, target()).unwrap()
        } else {
            Compiler::compile(source, target()).unwrap()
        };
        let stem = format!("boundary-{isa:?}-{}", self.name());
        let function = self.function() as *const () as usize;
        assert_eq!(start.checked_sub(function), Some(4));
        let native_length = end
            .checked_add(4)
            .and_then(|end| end.checked_sub(function))
            .expect("native ABI return label");
        // SAFETY: 常驻函数由前导HINT、刚核对的算法体和紧随的RET组成。
        let native = unsafe { std::slice::from_raw_parts(function as *const u8, native_length) };
        std::fs::write(directory.join(format!("{stem}.native-code")), native).unwrap();
        std::fs::write(directory.join(format!("{stem}.source")), guest_bytes).unwrap();
        std::fs::write(directory.join(format!("{stem}.code")), artifact.code()).unwrap();
        std::fs::write(
            directory.join(format!("{stem}.points")),
            format!(
                "{:#?}\n{:#?}\n",
                artifact.state_points(),
                artifact.layouts()
            ),
        )
        .unwrap();
        let executable = arena.publish(Arc::new(artifact)).unwrap();
        let artifact = executable.artifact();
        let source = artifact.source();
        let rx_entry = executable.mapping.execute.as_ptr() as usize + executable.offset;
        std::fs::write(
            directory.join(format!("{stem}.identity")),
            format!(
                "target={:?}\nguest_isa={isa:?}\nnative_reference_isa=A64\nsource_xxh3={:032x}\nnative_source_xxh3={:032x}\ncode_xxh3={:032x}\nnative_function={function:#018x}\nnative_source={start:#018x}\nnative_source_end={end:#018x}\nguest_pc={:#018x}\nguest_source_bytes={:#018x}\nfinal_rx_entry={rx_entry:#018x}\naslr_layout_fixed=false\n",
                artifact.target(),
                xxhash_rust::xxh3::xxh3_128(guest_bytes),
                xxhash_rust::xxh3::xxh3_128(bytes),
                xxhash_rust::xxh3::xxh3_128(artifact.code()),
                source.start(),
                source.segments()[0].bytes().as_ptr() as usize,
            ),
        )
        .unwrap();
        executable
    }
}

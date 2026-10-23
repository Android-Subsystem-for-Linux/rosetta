//! 原16输入的同源计算体；汇编从旧测量机械提取，不依赖旧引擎。

core::arch::global_asm!(include_str!("kernels.S"), include_str!("kernels/tree.S"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kernel {
    Empty,
    Tree,
    Walk,
    Quad,
    Scan,
    Stride,
}

impl Kernel {
    pub(super) fn selected(value: &str) -> (Self, usize) {
        let (name, nodes) = value.split_once(':').expect("kernel:nodes is required");
        let nodes = nodes.parse().expect("nodes must be decimal");
        assert!([8192, 131072, 262144].contains(&nodes));
        let kernel = match name {
            "empty" => Self::Empty,
            "recursive_tree" => Self::Tree,
            "pointer_walk" => Self::Walk,
            "pointer_quad" => Self::Quad,
            "linear_scan" => Self::Scan,
            "register_stride" => Self::Stride,
            _ => panic!("unknown original algorithm {name}"),
        };
        assert!(kernel != Self::Empty || nodes == 8192);
        (kernel, nodes)
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Tree => "recursive_tree",
            Self::Walk => "pointer_walk",
            Self::Quad => "pointer_quad",
            Self::Scan => "linear_scan",
            Self::Stride => "register_stride",
        }
    }

    pub(super) fn repeats(self, nodes: usize) -> usize {
        match self {
            Self::Empty => 1,
            Self::Tree => 40,
            Self::Walk | Self::Quad => 1_048_576 / nodes,
            Self::Scan | Self::Stride => 4_194_304 / nodes,
        }
    }

    pub(super) fn checksum(self, nodes: usize) -> u64 {
        if self == Self::Empty {
            return 0;
        }
        nodes as u64 * (nodes as u64 - 1) / 2
            * self.repeats(nodes) as u64
            * if self == Self::Quad { 4 } else { 1 }
    }

    pub(super) fn clobbered(self) -> u32 {
        match self {
            Self::Empty => 1,
            Self::Tree => 0b111 | (1 << 8),
            Self::Walk => 1 | (0b11_1111 << 3),
            Self::Quad => 1 | (0xff << 3) | (1 << 12),
            Self::Scan => 1 | (1 << 3) | (0b111 << 5),
            Self::Stride => 1 | (0b11111 << 3),
        }
    }

    pub(super) fn data(self, nodes: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(nodes * 24);
        for index in 0..nodes {
            let left = if matches!(self, Self::Walk | Self::Quad) {
                (index * 1_664_525 + 1_013_904_223) & (nodes - 1)
            } else {
                index * 2 + 1
            };
            for value in [index, left, index * 2 + 2] {
                bytes.extend_from_slice(&(value as u64).to_le_bytes());
            }
        }
        bytes
    }

    pub(super) fn source(self) -> &'static [u8] {
        unsafe extern "C" {
            fn shim_bench_empty();
            fn shim_bench_tree();
            fn shim_bench_walk();
            fn shim_bench_quad();
            fn shim_bench_scan();
            fn shim_bench_stride();
            static shim_bench_empty_end: u8;
            static shim_bench_tree_end: u8;
            static shim_bench_walk_end: u8;
            static shim_bench_quad_end: u8;
            static shim_bench_scan_end: u8;
            static shim_bench_stride_end: u8;
        }
        let (start, end) = match self {
            Self::Empty => (
                shim_bench_empty as *const u8,
                &raw const shim_bench_empty_end,
            ),
            Self::Tree => (shim_bench_tree as *const u8, &raw const shim_bench_tree_end),
            Self::Walk => (shim_bench_walk as *const u8, &raw const shim_bench_walk_end),
            Self::Quad => (shim_bench_quad as *const u8, &raw const shim_bench_quad_end),
            Self::Scan => (shim_bench_scan as *const u8, &raw const shim_bench_scan_end),
            Self::Stride => (
                shim_bench_stride as *const u8,
                &raw const shim_bench_stride_end,
            ),
        };
        let length = end as usize - start as usize;
        assert!(length > 0 && length <= 4092 && length.is_multiple_of(4));
        unsafe { std::slice::from_raw_parts(start, length) }
    }
}

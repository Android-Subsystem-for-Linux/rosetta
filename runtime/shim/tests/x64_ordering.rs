//! x64 内存序按 Box64 默认 STRONGMEM=0：普通访存不加围栏，显式 fence 与 LOCK 保留。
use shim::{
    backend::{Artifact, Compiler},
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

const DMB_MASK: u32 = !0xf00;
const DMB: u32 = 0xd503_30bf;

fn compile(bytes: &[u8]) -> Artifact {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    Compiler::compile(
        Source::new(Isa::X64, 0x8000, bytes.to_vec()).unwrap(),
        target,
    )
    .unwrap()
}

/// 产物中所有 DMB 的 CRm 选项。
fn barriers(artifact: &Artifact) -> Vec<u32> {
    artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_le_bytes(*bytes))
        .filter(|word| word & DMB_MASK == DMB)
        .map(|word| (word >> 8) & 15)
        .collect()
}

#[test]
fn explicit_fences_map_to_box64_system_barriers() {
    for (bytes, option) in [
        ([0x0f, 0xae, 0xe8], 0b1101), // LFENCE → DMB LD。
        ([0x0f, 0xae, 0xf0], 0b1111), // MFENCE → DMB SY。
        ([0x0f, 0xae, 0xf8], 0b1110), // SFENCE → DMB ST。
    ] {
        assert_eq!(barriers(&compile(&bytes)), [option], "{bytes:02x?}");
    }
}

#[test]
fn ordinary_accesses_emit_no_barrier() {
    for bytes in [
        &[0x8b, 0x07][..],         // MOV EAX,[RDI]。
        &[0xc7, 0x07, 1, 0, 0, 0], // MOV dword [RDI],1。
        &[0x83, 0x07, 1],          // ADD dword [RDI],1。
        &[0xf7, 0x17],             // NOT dword [RDI]。
        &[0x50, 0x58],             // PUSH RAX；POP RAX。
        &[0x0f, 0x10, 0x07],       // MOVUPS XMM0,[RDI]。
        &[0x0f, 0x11, 0x07],       // MOVUPS [RDI],XMM0。
        &[0xf3, 0xa5],             // REP MOVSD。
    ] {
        assert_eq!(barriers(&compile(bytes)), [], "{bytes:02x?}");
    }
}

#[test]
fn locked_read_modify_write_keeps_full_barriers() {
    // LOCK ADD dword [RDI],1 与内存 XCHG（隐式 LOCK）。
    for bytes in [&[0xf0, 0x83, 0x07, 1][..], &[0x87, 0x07]] {
        let options = barriers(&compile(bytes));
        assert!(!options.is_empty(), "{bytes:02x?}");
        assert!(
            options.iter().all(|&option| option == 0b1011),
            "{bytes:02x?}"
        );
    }
}

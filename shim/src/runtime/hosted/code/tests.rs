use super::*;
use crate::target::A64Features;

#[test]
fn reuse_requires_the_actual_source_bytes_and_pc() {
    let features = A64Features::new(false);
    let mut code = Code::new(Target::new(features, features).unwrap()).unwrap();
    let nop = 0xd503_201fu32.to_le_bytes();
    let source = Source::new(Isa::A64, 0x1ffc, nop.as_slice()).unwrap();
    let original = code.publish(source.clone()).unwrap();
    assert!(Arc::ptr_eq(&original, &code.publish(source).unwrap()));
    let elsewhere = code
        .publish(Source::new(Isa::A64, 0x2000, nop.as_slice()).unwrap())
        .unwrap();
    assert!(!Arc::ptr_eq(&original, &elsewhere));
    let add = 0x9100_0400u32.to_le_bytes();
    let changed = code
        .publish(Source::new(Isa::A64, 0x1ffc, add.as_slice()).unwrap())
        .unwrap();
    assert!(!Arc::ptr_eq(&original, &changed));
    assert!(Arc::ptr_eq(&changed, &code.get(0x1ffc).unwrap()));
    assert_eq!(original.artifact().source().bytes(), nop);
    assert_eq!(changed.artifact().source().bytes(), add);
    let crossing = Source::new(Isa::A64, 0x1ffc, [nop, nop].concat()).unwrap();
    assert_eq!(
        code.publish(crossing).err().unwrap().kind(),
        io::ErrorKind::InvalidInput
    );
}

//! 对实际提交原语检查围栏位置，不依赖候选路径总数。
use shim::backend::Artifact;

pub fn ordered_memory_updates(artifact: &Artifact) {
    const DMB_ISH: u32 = 0xd503_3bbf;
    let points = artifact.state_points();
    let first_access = points.iter().find(|point| point.memory).unwrap().start as usize;
    assert!(
        artifact.code()[..first_access]
            .as_chunks::<4>()
            .0
            .iter()
            .any(|bytes| u32::from_le_bytes(*bytes) == DMB_ISH)
    );
    let mut commits = 0;
    for pair in points.windows(2) {
        let [before, after] = pair else {
            unreachable!()
        };
        if !before.memory
            || artifact.layouts()[after.layout as usize]
                .complete_atomic
                .is_none()
        {
            continue;
        }
        assert_eq!(before.end, after.start);
        let offset = after.start as usize;
        let word = u32::from_le_bytes(artifact.code()[offset..offset + 4].try_into().unwrap());
        assert_eq!(word, DMB_ISH, "commit offset={offset}");
        commits += 1;
    }
    assert!(commits != 0);
}

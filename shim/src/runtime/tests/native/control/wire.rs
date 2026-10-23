use super::*;
use std::ops::Range;

#[derive(Debug)]
pub(super) struct Metadata {
    pub pid: i32,
    pub tid: i32,
    pub helper: Range<u64>,
    pub compare: Range<u64>,
    pub prefix: Range<u64>,
    pub message: u64,
    pub leave: u64,
}

impl Metadata {
    pub fn write(program: &Program, message: &AtomicU32, writer: &mut impl Write) {
        let helper = Case::helper();
        let compare = Case::compare();
        let target = &program.target;
        let start = target.mapping.execute.as_ptr() as u64 + target.offset as u64;
        writeln!(
            writer,
            "CHAIN {} {} {} {} {} {} {} {} {} {}",
            std::process::id(),
            unsafe { libc::syscall(libc::SYS_gettid) },
            helper.start,
            helper.end,
            compare.start,
            compare.end,
            start + u64::from(target.artifact().chain_offset().unwrap()),
            start + target.artifact().code().len() as u64,
            message as *const AtomicU32 as u64,
            Case::leave()
        )
        .unwrap();
        writer.flush().unwrap();
    }

    pub fn parse(line: &str) -> Self {
        let fields: Vec<_> = line.split_whitespace().collect();
        assert_eq!(fields.len(), 11);
        assert_eq!(fields[0], "CHAIN");
        let value: Vec<u64> = fields[1..]
            .iter()
            .map(|part| part.parse().unwrap())
            .collect();
        let metadata = Self {
            pid: value[0].try_into().unwrap(),
            tid: value[1].try_into().unwrap(),
            helper: value[2]..value[3],
            compare: value[4]..value[5],
            prefix: value[6]..value[7],
            message: value[8],
            leave: value[9],
        };
        let helper = Case::helper();
        let compare = Case::compare();
        assert_eq!(
            metadata.helper.end - metadata.helper.start,
            helper.end - helper.start
        );
        assert_eq!(
            metadata.compare.end - metadata.compare.start,
            compare.end - compare.start
        );
        let target = Program::target();
        assert_eq!(
            metadata.prefix.end - metadata.prefix.start,
            target.code().len() as u64 - u64::from(target.chain_offset().unwrap())
        );
        metadata
    }

    pub fn target(&self, case: Case) -> u64 {
        let range = match case.segment {
            Segment::Helper => &self.helper,
            Segment::Compare => &self.compare,
            Segment::Prefix | Segment::PendingPrefix => &self.prefix,
        };
        assert!(case.offset < range.end - range.start && case.offset.is_multiple_of(4));
        range.start + case.offset
    }
}

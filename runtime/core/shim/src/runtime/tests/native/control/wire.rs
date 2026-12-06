use super::*;
use std::ops::Range;

#[derive(Debug)]
pub(super) struct Metadata {
    pub pid: i32,
    pub tid: i32,
    /// 调用方出口查表与目标入口的绝对地址范围；目标未发布时为空。
    pub exit: Range<u64>,
    pub entry: Range<u64>,
    pub message: u64,
    pub leave: u64,
}

impl Metadata {
    pub fn write(program: &Program, mode: Mode, message: &AtomicU32, writer: &mut impl Write) {
        let caller = program.caller.code_address();
        let exit = Case::exit(&Program::caller_artifact(mode));
        // 晚发布的目标还没有地址；入口段在子进程中按实际发布后的地址无从预知。
        let entry = program.target.as_ref().map_or(0..0, |target| {
            target.code_address()..target.code_address() + 4
        });
        writeln!(
            writer,
            "CHAIN {} {} {} {} {} {} {} {}",
            std::process::id(),
            unsafe { libc::syscall(libc::SYS_gettid) },
            caller + exit.start,
            caller + exit.end,
            entry.start,
            entry.end,
            message as *const AtomicU32 as u64,
            Case::leave()
        )
        .unwrap();
        writer.flush().unwrap();
    }

    pub fn parse(line: &str) -> Self {
        let fields: Vec<_> = line.split_whitespace().collect();
        assert_eq!(fields.len(), 9);
        assert_eq!(fields[0], "CHAIN");
        let value: Vec<u64> = fields[1..]
            .iter()
            .map(|part| part.parse().unwrap())
            .collect();
        Self {
            pid: value[0].try_into().unwrap(),
            tid: value[1].try_into().unwrap(),
            exit: value[2]..value[3],
            entry: value[4]..value[5],
            message: value[6],
            leave: value[7],
        }
    }

    /// None 表示该段在本模式下没有可选的地址（目标未发布或晚发布）。
    pub fn target(&self, case: Case) -> Option<u64> {
        match case.segment {
            Segment::Exit => {
                let exit = Case::exit(&Program::caller_artifact(case.mode));
                assert!(exit.contains(&case.offset) && case.offset.is_multiple_of(4));
                Some(self.exit.start + (case.offset - exit.start))
            }
            Segment::Entry => (!self.entry.is_empty()).then(|| self.entry.start + case.offset),
        }
    }
}

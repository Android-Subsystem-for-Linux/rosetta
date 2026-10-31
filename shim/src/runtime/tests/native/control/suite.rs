use super::*;

impl Case {
    pub fn smoke() -> Vec<Self> {
        let caller = Program::caller_artifact(Mode::Hit);
        let exit = Self::exit(&caller);
        let make = |mode, segment, offset| Self {
            mode,
            segment,
            offset,
        };
        vec![
            make(Mode::Hit, Segment::Exit, exit.start),
            make(Mode::Hit, Segment::Exit, exit.start + 8),
            make(Mode::Hit, Segment::Exit, exit.end - 4),
            make(Mode::Hit, Segment::Entry, 0),
            make(Mode::Miss, Segment::Exit, exit.start + 4),
            make(Mode::Late, Segment::Exit, exit.end - 4),
        ]
    }

    pub fn all() -> Vec<Self> {
        let mut cases = Vec::new();
        for mode in [Mode::Hit, Mode::Late, Mode::Miss] {
            let caller = Program::caller_artifact(mode);
            // 晚发布与未准入的目标没有可预知的入口地址。
            let segments: &[Segment] = if mode == Mode::Hit {
                &[Segment::Exit, Segment::Entry]
            } else {
                &[Segment::Exit]
            };
            for &segment in segments {
                let range = Self {
                    mode,
                    segment,
                    offset: 0,
                }
                .range(&caller);
                cases.extend(range.step_by(4).map(|offset| Self {
                    mode,
                    segment,
                    offset,
                }));
            }
        }
        cases
    }
}

use super::*;

#[derive(Debug)]
pub(super) struct Metadata {
    pub pid: i32,
    pub tid: i32,
    pub code: std::ops::Range<u64>,
    pub message: u64,
    pub requested_mask: u64,
    pub effective_mask: u64,
    pub libc_rtmin: i32,
    pub transitions: [std::ops::Range<u64>; 4],
}

impl Metadata {
    pub fn parse(line: &str) -> Self {
        let fields: Vec<_> = line.split_whitespace().collect();
        assert_eq!(
            fields.len(),
            18,
            "unexpected native helper metadata: {line}"
        );
        assert_eq!(&fields[..2], &["META", "2"]);
        let numbers: Vec<u64> = fields[2..]
            .iter()
            .map(|field| field.parse().unwrap())
            .collect();
        let metadata = Self {
            pid: i32::try_from(numbers[0]).unwrap(),
            tid: i32::try_from(numbers[1]).unwrap(),
            code: numbers[2]..numbers[3],
            transitions: [
                numbers[4]..numbers[5],
                numbers[6]..numbers[7],
                numbers[8]..numbers[9],
                numbers[10]..numbers[11],
            ],
            message: numbers[12],
            requested_mask: numbers[13],
            effective_mask: numbers[14],
            libc_rtmin: i32::try_from(numbers[15]).unwrap(),
        };
        let reserved = (linux_raw_sys::general::SIGRTMIN as i32..metadata.libc_rtmin)
            .fold(0u64, |mask, signal| mask | (1 << (signal - 1)));
        assert_eq!(
            metadata.requested_mask & !metadata.effective_mask & !reserved,
            0
        );
        assert_eq!(metadata.effective_mask & !metadata.requested_mask, 0);
        assert!(metadata.pid > 0 && metadata.tid > 0 && metadata.pid != metadata.tid);
        for range in std::iter::once(&metadata.code).chain(&metadata.transitions) {
            assert!(
                range.start < range.end
                    && range.start.is_multiple_of(4)
                    && range.end.is_multiple_of(4)
            );
        }
        for (range, (_, start, end)) in metadata.transitions.iter().zip(Case::ranges()) {
            assert_eq!(
                range.end - range.start,
                end - start,
                "parent/child original text range length differs"
            );
        }
        metadata
    }

    pub fn target(&self, case: Case) -> u64 {
        let range = case
            .segment
            .range_index()
            .map_or(&self.code, |index| &self.transitions[index]);
        assert!(case.offset < range.end - range.start && case.offset.is_multiple_of(4));
        range.start + case.offset
    }
}

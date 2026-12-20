use super::Native;

impl Native {
    pub(in super::super) fn zero(size: u32, address: u64) -> u64 {
        macro_rules! sequence {
            ($load:literal, $store:literal) => {{
                let status: u64;
                unsafe {
                    core::arch::asm!(
                        "2:", $load, $store, "cbnz {status:w}, 2b",
                        address=in(reg)address, status=out(reg)status,
                        options(nostack,preserves_flags)
                    );
                }
                status
            }};
        }
        match size {
            0 => sequence!(
                "ldxrb wzr, [{address}]",
                "stxrb {status:w}, wzr, [{address}]"
            ),
            1 => sequence!(
                "ldxrh wzr, [{address}]",
                "stxrh {status:w}, wzr, [{address}]"
            ),
            2 => sequence!("ldxr wzr, [{address}]", "stxr {status:w}, wzr, [{address}]"),
            3 => sequence!("ldxr xzr, [{address}]", "stxr {status:w}, xzr, [{address}]"),
            _ => unreachable!(),
        }
    }
}

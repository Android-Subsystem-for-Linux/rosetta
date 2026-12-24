use super::Native;

impl Native {
    pub(in super::super) fn ordered(size: u32, address: u64, value: u64) -> u64 {
        macro_rules! sequence {
            ($store:literal, $load:literal) => {{
                let result: u64;
                unsafe {
                    core::arch::asm!(
                        $store, $load, address=in(reg)address, value=in(reg)value,
                        result=out(reg)result, options(nostack,preserves_flags)
                    );
                }
                result
            }};
        }
        match size {
            0 => sequence!(
                "stlrb {value:w}, [{address}]",
                "ldarb {result:w}, [{address}]"
            ),
            1 => sequence!(
                "stlrh {value:w}, [{address}]",
                "ldarh {result:w}, [{address}]"
            ),
            2 => sequence!(
                "stlr {value:w}, [{address}]",
                "ldar {result:w}, [{address}]"
            ),
            3 => sequence!("stlr {value}, [{address}]", "ldar {result}, [{address}]"),
            _ => unreachable!(),
        }
    }
}

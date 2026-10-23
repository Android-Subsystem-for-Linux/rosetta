use super::Native;

impl Native {
    pub(in super::super) fn update(
        size: u32,
        acquire: bool,
        release: bool,
        address: u64,
        mask: u64,
    ) -> (u64, u64) {
        macro_rules! sequence {
            ($load:literal, $orr:literal, $store:literal) => {{
                let value: u64;
                let status: u64;
                unsafe {
                    core::arch::asm!(
                        "2:", $load, $orr, $store, "cbnz {status:w}, 2b",
                        address=in(reg)address, mask=in(reg)mask,
                        value=out(reg)value, status=out(reg)status,
                        options(nostack,preserves_flags)
                    );
                }
                (value, status)
            }};
        }
        macro_rules! ordering {
            ($load:literal, $acquire:literal, $orr:literal, $store:literal, $release:literal) => {
                match (acquire, release) {
                    (false, false) => sequence!($load, $orr, $store),
                    (true, false) => sequence!($acquire, $orr, $store),
                    (false, true) => sequence!($load, $orr, $release),
                    (true, true) => sequence!($acquire, $orr, $release),
                }
            };
        }
        match size {
            0 => ordering!(
                "ldxrb {value:w}, [{address}]",
                "ldaxrb {value:w}, [{address}]",
                "orr {value:w}, {value:w}, {mask:w}",
                "stxrb {status:w}, {value:w}, [{address}]",
                "stlxrb {status:w}, {value:w}, [{address}]"
            ),
            1 => ordering!(
                "ldxrh {value:w}, [{address}]",
                "ldaxrh {value:w}, [{address}]",
                "orr {value:w}, {value:w}, {mask:w}",
                "stxrh {status:w}, {value:w}, [{address}]",
                "stlxrh {status:w}, {value:w}, [{address}]"
            ),
            2 => ordering!(
                "ldxr {value:w}, [{address}]",
                "ldaxr {value:w}, [{address}]",
                "orr {value:w}, {value:w}, {mask:w}",
                "stxr {status:w}, {value:w}, [{address}]",
                "stlxr {status:w}, {value:w}, [{address}]"
            ),
            3 => ordering!(
                "ldxr {value}, [{address}]",
                "ldaxr {value}, [{address}]",
                "orr {value}, {value}, {mask}",
                "stxr {status:w}, {value}, [{address}]",
                "stlxr {status:w}, {value}, [{address}]"
            ),
            _ => unreachable!(),
        }
    }
}

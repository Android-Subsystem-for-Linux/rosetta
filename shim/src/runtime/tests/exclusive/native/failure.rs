use super::Native;

impl Native {
    pub(in super::super) fn failed_store(
        size: u32,
        address: u64,
        value: u64,
        load: bool,
    ) -> (u64, u64) {
        macro_rules! sequence {
            ($load:literal, $store:literal) => {{
                let mut data = value;
                let status: u64;
                if load {
                    unsafe {
                        core::arch::asm!(
                            $load, "clrex", $store,
                            address=in(reg)address, data=inout(reg)data,
                            status=out(reg)status, options(nostack,preserves_flags)
                        );
                    }
                } else {
                    unsafe {
                        core::arch::asm!(
                            "clrex", $store, address=in(reg)address, data=in(reg)data,
                            status=out(reg)status, options(nostack,preserves_flags)
                        );
                    }
                }
                (data, status)
            }};
        }
        match size {
            0 => sequence!(
                "ldxrb {data:w}, [{address}]",
                "stxrb {status:w}, {data:w}, [{address}]"
            ),
            1 => sequence!(
                "ldxrh {data:w}, [{address}]",
                "stxrh {status:w}, {data:w}, [{address}]"
            ),
            2 => sequence!(
                "ldxr {data:w}, [{address}]",
                "stxr {status:w}, {data:w}, [{address}]"
            ),
            3 => sequence!(
                "ldxr {data}, [{address}]",
                "stxr {status:w}, {data}, [{address}]"
            ),
            _ => unreachable!(),
        }
    }
}

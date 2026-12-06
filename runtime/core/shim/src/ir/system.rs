//! 地址型 cache 操作与不带数据地址的 barrier；不隐含全局代码失效。

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CacheOp {
    CleanToPou,
    CleanToPoc,
    CleanInvalidateToPoc,
    Zero,
    InvalidateInstruction,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BarrierOp {
    Dmb,
    Dsb,
    Isb,
}

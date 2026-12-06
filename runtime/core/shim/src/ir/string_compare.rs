//! SSE4.2 字符串比较的结果形式。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StringCompareResult {
    Index,
    Mask,
}

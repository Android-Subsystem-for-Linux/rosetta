//! 含真实 guest 等待循环的测试由独立进程拥有，超时必须杀回并回收。
use super::*;

impl Fixture {
    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated_with_args(
            &format!("runtime::tests::atomic::{name}"),
            &["--ignored"],
        )
    }
}

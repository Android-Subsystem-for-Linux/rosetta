//! 使用正式地址映射路径验证 systrap 队列。

#[path = "worker_queue_probe.rs"]
mod implementation;

fn main() {
    implementation::run(true);
}

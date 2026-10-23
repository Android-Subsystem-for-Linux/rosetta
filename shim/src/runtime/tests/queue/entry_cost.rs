//! 真实 Queue token 的 NOP API 分层；不是普通程序、Box64 或纯翻译成本。
//! Native Kernel 复用 boundary_cost 的原 C ABI 汇编，函数体不变。

mod layer;
mod protocol;
mod report;
mod timing;

use super::*;
use crate::{
    backend::Compiler,
    runtime::tests::boundary_cost::kernel::Kernel,
    runtime::{Arena, Executable, ExecutionThread, queue::Context},
};
use layer::Layer;
use protocol::Gate;
use std::{io::Write, os::fd::OwnedFd, path::Path};
use timing::Measurement;

const SEED: u64 = 0x2468_ace0_1357_9bdf;
const REPETITIONS: usize = 131072;
const SAMPLES: usize = 8;
const CID: u32 = 3;
const TID: u32 = 1;

struct Probe<'a> {
    code: &'a Executable,
    control: &'a RunControl,
    base: u64,
    cpu: i32,
}

#[test]
#[ignore = "explicit same-device real Queue entry API timing diagnostic"]
fn real_context_entry_cost_probe() {
    let cpu = Measurement::configured_cpu();
    let directory = std::env::var("SHIM_EMIT_DIR").expect("SHIM_EMIT_DIR is required");
    let directory = Path::new(&directory).join("queue-entry-cost");
    std::fs::create_dir_all(&directory).unwrap();
    let mut arena = Arena::new(65536).unwrap();
    let code = Kernel::Nop.publish(Isa::A64, &mut arena, &directory);
    // 用真实 SVC 完成 token；不把 NOP Fallthrough 冒充 syscall 结果。
    let finish = super::super::executable(Isa::A64, &0xd400_0001u32.to_le_bytes());
    let fixture = Fixture::new();
    let queue = fixture.queue().unwrap();
    let mut initial = Frame::new(Isa::A64);
    initial.pc = code.artifact().source().start();
    initial.gpr[0] = SEED;
    fixture.peer.seed(CID, &initial);
    fixture.peer.enqueue(CID);
    let mut worker = fixture.thread(&queue, TID).unwrap();
    let control = RunControl::default();
    let mut context = worker.wait(&control).unwrap().unwrap();
    assert_eq!(context.id(), CID);
    assert_eq!(context.frame(), &initial);
    let probe = Probe {
        code: &code,
        control: &control,
        base: fixture.space.lock().unwrap().window_base().unwrap(),
        cpu,
    };
    let mut rows = probe.method(&context);
    for sample in 0..SAMPLES {
        for order in 0..Layer::ALL.len() {
            // 四层轮换位置；第二组四批倒序，避免固定先后次序。
            let index = if sample < 4 {
                (sample + order) % 4
            } else {
                (sample + 4 - order) % 4
            };
            let layer = Layer::ALL[index];
            // 同一 Context 一直持票；每批新建执行者/绑定仅发生在计时外。
            let (mut execution, writer) = layer.attach();
            probe.warmup(layer, &mut execution, &mut context);
            let before = Gate::capture(&fixture.peer);
            let measurement = probe.batch(layer, &mut execution, &mut context);
            let after = Gate::capture(&fixture.peer);
            fixture.peer.counts(1, 0, 1);
            rows.push_str(&probe.row(sample, order, layer, measurement, &before, &after));
            drop(execution); // receiver 必须先于仍保持存活的 idle writer 关闭。
            drop(writer);
        }
    }
    let mut execution = ExecutionThread::new().unwrap();
    context.frame_mut().pc = finish.artifact().source().start();
    let event =
        unsafe { context.execute(&mut execution, &finish, probe.base, &control, None) }.unwrap();
    assert_eq!(event, Stop::Boundary(ExitKind::Syscall));
    let expected = context.frame().clone();
    context.complete(event).unwrap();
    Gate::completed(&fixture.peer, &expected);
    assert_eq!(
        fixture.peer.read_frame(CID),
        protocol::visible_frame(expected)
    );
    fixture.peer.counts(1, 0, 0);
    drop(execution);
    drop(worker);
    fixture.peer.counts(0, 0, 0);
    let path = directory.join("entry-cost.jsonl");
    std::fs::write(&path, &rows).unwrap();
    std::io::stdout().write_all(rows.as_bytes()).unwrap();
    eprintln!(
        "real Queue entry timing diagnostic saved to {}",
        path.display()
    );
}

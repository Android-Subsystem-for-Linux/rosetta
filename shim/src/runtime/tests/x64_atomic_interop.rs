//! 在真实原子写入词前暂停，用另一个执行线程的普通 MOV 检查混合原子性。
mod cases;
use super::*;
use crate::runtime::tests::{notice, x64_fixture::Fixture};
use cases::Scenario;
use std::{
    io::Read,
    os::fd::AsRawFd,
    sync::atomic::{AtomicU32, Ordering},
};

const PC: u64 = 0x7000;
const PEER_BYTE: u8 = 0x7f;

#[test]
#[ignore = "native alignment diagnostic: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_atomic_interop::native_pair_alignment --ignored"]
fn native_pair_alignment() {
    use crate::runtime::tests::context_faults::native::{self, Access};
    // SAFETY: getauxval 只读取当前进程发布的辅助向量。
    assert_ne!(
        unsafe { libc::getauxval(libc::AT_HWCAP) } & libc::HWCAP_ATOMICS,
        0
    );
    let fixture = Fixture::new(128 * 1024);
    let base = fixture.memory.base() + 0x4000;
    Access::ComparePair.capture();
    // SAFETY: 整个16字节对齐范围可读写；探针使用的寄存器都是ABI易失寄存器。
    unsafe { Access::ComparePair.enter(base as *mut u8, 0) };
    for offset in [1, 2, 4, 8, 15] {
        // SAFETY: 对应的16字节范围仍可读写，串行原生oracle捕获该CASP的对齐故障。
        let fault =
            unsafe { native::reference(Access::ComparePair, (base + offset) as *mut u8, 0) }
                .unwrap();
        assert_eq!((fault.signal, fault.code), (libc::SIGBUS, libc::BUS_ADRALN));
        assert_eq!(fault.address, base + offset);
        assert_eq!(fault.pc, fault.expected_pc);
        eprintln!("native CASPAL offset={offset}: SIGBUS/BUS_ADRALN");
    }
}

#[test]
#[ignore = "deterministic interop diagnostic: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_atomic_interop --ignored"]
fn paused_rmw_and_plain_store_have_a_valid_atomic_order() {
    run_scenarios(
        "paused_rmw_and_plain_store_have_a_valid_atomic_order",
        Scenario::all(),
    );
}

#[test]
#[ignore = "cross-boundary diagnostic: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_atomic_interop::crossing_rmw_and_plain_store --ignored"]
fn crossing_rmw_and_plain_store_have_a_valid_atomic_order() {
    run_scenarios(
        "crossing_rmw_and_plain_store_have_a_valid_atomic_order",
        Scenario::crossing(),
    );
}

fn run_scenarios(function: &str, scenarios: Vec<Scenario>) {
    if let Some(name) = notice::child_case() {
        let scenario = scenarios
            .into_iter()
            .find(|case| case.name() == name)
            .expect("known interop scenario");
        child(scenario);
    }
    for scenario in scenarios {
        notice::run_with_peer(
            module_path!(),
            function,
            &scenario.name(),
            scenario.crosses_atomic_range(),
        );
    }
}

fn write_offset(fixture: &mut Fixture, artifact: &Artifact, scenario: &Scenario) -> usize {
    for point in artifact.state_points().iter().filter(|point| point.memory) {
        let next = artifact
            .state_points()
            .iter()
            .find(|next| next.start == point.end);
        let Some(next) = next else { continue };
        if artifact.layouts()[next.layout as usize]
            .complete_atomic
            .is_none()
        {
            continue;
        }
        let offset = point.end as usize - 4;
        let code = fixture.publish(artifact.with_trap(offset));
        fixture.write(scenario.slot(), 0);
        let mut state = scenario.state(fixture);
        match fixture.execute(&code, &mut state) {
            Stop::Fault(fault) => {
                assert_eq!(fault.signal(), libc::SIGTRAP);
                return offset;
            }
            Stop::Boundary(ExitKind::Fallthrough) => {}
            other => panic!("write offset={offset} case={}: {other:?}", scenario.name()),
        }
    }
    panic!("no reachable atomic write for {}", scenario.name())
}

fn child(scenario: Scenario) -> ! {
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new(128 * 1024);
    let slot = scenario.slot();
    let artifact = Fixture::artifact(PC, scenario.bytes(), Fixture::x64_target(scenario.lse));
    let offset = write_offset(&mut fixture, &artifact, &scenario);
    let code = fixture.publish(artifact);
    let peer = fixture.code(
        0x8000,
        &[0xc6, 0x43, scenario.peer_displacement(), PEER_BYTE],
    );
    fixture.write(slot, 0);
    let base = fixture.memory.base();
    let before_memory = fixture.bytes();
    let phase = AtomicU32::new(0);
    // SAFETY: receiver 是独占控制pipe读端；去掉 O_NONBLOCK 使 peer 在触发前等待。
    assert_eq!(
        unsafe { libc::fcntl(receiver.as_raw_fd(), libc::F_SETFL, 0) },
        0
    );
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let mut input = std::fs::File::from(receiver);
            let mut execution = ExecutionThread::new().unwrap();
            let mut state = frame(Isa::X64);
            state.gpr[3] = slot;
            input.read_exact(&mut [0u8]).unwrap();
            // SAFETY: gettid 无指针参数，记录实际执行线程供父进程观察等待状态。
            let tid = unsafe { libc::syscall(libc::SYS_gettid) } as u32;
            phase.store(tid, Ordering::Release);
            // SAFETY: fixture 持有共享可写窗口至 scope 结束，peer 只写其中一个字节。
            assert_eq!(
                unsafe { execution.run(&peer, &mut state, base) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            phase.store(u32::MAX, Ordering::Release);
        });
        let before = scenario.state(&fixture);
        let mut state = before.clone();
        let target = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
        notice::stop(&mut output, target, &phase);
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        worker.join().unwrap();
        let memory = fixture.bytes();
        scenario.check(&before, &state, &before_memory, &memory);
    });
    drop(fixture);
    notice::finish(&format!("atomic/plain-store interop {}", scenario.name()));
}

#[test]
fn wide_atomic_faults_keep_the_original_operand_address_and_state() {
    use crate::runtime::tests::x64_fixture::guard::{FaultPage, Guard};
    for scenario in Scenario::all()
        .into_iter()
        .filter(|case| case.offset != 0 && case.peer_inside)
    {
        let mut fixture = Fixture::new(128 * 1024);
        let code = fixture.publish(Fixture::artifact(
            PC,
            scenario.bytes(),
            Fixture::x64_target(scenario.lse),
        ));
        for page in [
            FaultPage::ReadOnly,
            FaultPage::NoAccess,
            FaultPage::EndOfFile,
        ] {
            let slot = scenario.slot();
            let guard = Guard::new(&mut fixture.memory, slot as usize & !0xfff, page);
            fixture.write(slot, 0);
            let before = scenario.state(&fixture);
            let mut memory = fixture.bytes();
            guard.arm(&mut fixture.memory);
            let maps = guard.mappings(&fixture.memory);
            let mut state = before.clone();
            let stop = fixture.execute(&code, &mut state);
            let reference = guard.write_fault_reference(&fixture.memory, slot);
            guard.restore(&mut fixture.memory, &mut memory);
            let Stop::Fault(fault) = stop else {
                panic!("{} {page:?}: {stop:?}", scenario.name())
            };
            guard.check(&fault, &reference, slot, 8, &scenario.name(), &maps);
            assert_eq!(fault.address(), slot);
            assert_eq!(state, before);
            assert_eq!(fixture.bytes(), memory);
        }
    }
}

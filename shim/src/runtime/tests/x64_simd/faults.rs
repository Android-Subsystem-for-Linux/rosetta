use super::recovery::{Effect, Probe};
use super::*;
use crate::runtime::tests::{
    context_faults::native::{self, Access},
    x64_fixture::guard::{FaultPage, Guard},
};

#[test]
fn actual_load_store_faults_keep_old_xmm_and_prefix_then_retry_current_memory() {
    for probe in Probe::all() {
        for prefix in [false, true] {
            for slot in [SLOT, probe.slot()] {
                let mut pages = vec![slot & !4095, (slot + probe.width as u64 - 1) & !4095];
                pages.dedup();
                for page in pages {
                    for protection in [
                        FaultPage::NoAccess,
                        FaultPage::EndOfFile,
                        FaultPage::ReadOnly,
                    ] {
                        run(probe, prefix, slot, page, protection, false);
                    }
                }
            }
        }
    }
}

fn run(probe: Probe, prefix: bool, slot: u64, page: u64, protection: FaultPage, lse: bool) {
    let mut fixture = Fixture::new(CAPACITY);
    let target = Fixture::x64_target(lse);
    let code = fixture.publish(Fixture::artifact(PC, &probe.program(prefix), target));
    let guard = Guard::new(&mut fixture.memory, page as usize, protection);
    let mut snapshot = probe.snapshot(&mut fixture, prefix, slot);
    guard.arm(&mut fixture.memory);
    let mappings = guard.mappings(&fixture.memory);
    let mut actual = snapshot.trace[0].clone();
    let stop = fixture.execute(&code, &mut actual);
    if matches!(protection, FaultPage::ReadOnly) && !matches!(probe.effect, Effect::Store) {
        guard.restore(&mut fixture.memory, &mut snapshot.memory);
        assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
        assert_eq!(actual, snapshot.after);
        assert_eq!(fixture.bytes(), snapshot.memory);
        return;
    }
    // SAFETY: 夹具持有仍受保护的真实映射，oracle只访问已知故障地址。
    let reference = unsafe {
        native::reference(
            if matches!(protection, FaultPage::ReadOnly) {
                Access::StoreByte
            } else {
                Access::Load
            },
            (fixture.memory.base() + slot.max(page)) as *mut u8,
            0,
        )
    }
    .unwrap();
    guard.restore(&mut fixture.memory, &mut snapshot.memory);
    let Stop::Fault(fault) = stop else {
        panic!("{} {protection:?}: {stop:?}", probe.name);
    };
    guard.check(&fault, &reference, slot, probe.width, probe.name, &mappings);
    let ready = snapshot.trace.last().unwrap();
    assert_eq!(
        &actual, ready,
        "{} prefix={prefix} {protection:?}",
        probe.name
    );
    assert_eq!(fixture.bytes(), snapshot.memory, "partial SSE store");
    let input = vector(9, 0x81);
    fixture.write_bytes(slot as usize, &input);
    let memory = probe.memory_after(ready, slot, &fixture.bytes());
    let resume = fixture.publish(Fixture::artifact(ready.pc, probe.bytes, target));
    assert_eq!(
        fixture.execute(&resume, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual, probe.apply(ready, input));
    assert_eq!(fixture.bytes(), memory);
}

#[test]
#[ignore = "Android LSE: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_simd::faults::lse --ignored"]
fn lse_write_probes_preserve_the_vector_and_prefix_at_either_faulting_page() {
    for probe in Probe::all()
        .into_iter()
        .filter(|probe| !probe.aligned && matches!(probe.effect, Effect::Store))
    {
        let slot = probe.slot();
        for page in [slot & !4095, (slot + probe.width as u64 - 1) & !4095] {
            for protection in [
                FaultPage::NoAccess,
                FaultPage::EndOfFile,
                FaultPage::ReadOnly,
            ] {
                run(probe, true, slot, page, protection, true);
            }
        }
    }
}

#[test]
fn movd_at_the_end_of_a_readable_page_never_reads_the_next_four_bytes() {
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(PC, &[0x66, 0x0f, 0x6e, 0x13]);
    fixture.write_bytes(0x5ffc, &[1, 2, 3, 4]);
    fixture
        .memory
        .protect(0x6000, 4096, libc::PROT_NONE)
        .unwrap();
    let mut actual = state(&fixture);
    actual.gpr[3] = 0x5ffc;
    let mut expected = finish(&actual, 4);
    expected.q[2] = [0; 16];
    expected.q[2][..4].copy_from_slice(&[1, 2, 3, 4]);
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual, expected);
}

use super::recovery::{Effect, Probe};
use super::*;

#[test]
fn actual_load_store_faults_keep_old_xmm_and_retry_current_memory() {
    for probe in Probe::all() {
        for prefix in [false, true] {
            for slot in [SLOT, probe.slot()] {
                let page_size = rustix::param::page_size() as u64;
                let mut pages = vec![
                    slot & !(page_size - 1),
                    (slot + probe.width as u64 - 1) & !(page_size - 1),
                ];
                pages.dedup();
                for page in pages {
                    for protection in [
                        FaultPage::NoAccess,
                        FaultPage::EndOfFile,
                        FaultPage::ReadOnly,
                    ] {
                        run(probe, prefix, slot, page, protection);
                    }
                }
            }
        }
    }
}

fn run(probe: Probe, prefix: bool, slot: u64, page: u64, protection: FaultPage) {
    let mut fixture = Fixture::new(CAPACITY);
    let target = Fixture::x64_target(false);
    let code = fixture.publish(Fixture::artifact(PC, &probe.program(prefix), target));
    if matches!(protection, FaultPage::ReadOnly) && !matches!(probe.effect, Effect::Store) {
        let guard = Guard::new(&mut fixture.memory, page as usize, protection);
        let mut snapshot = probe.snapshot(&mut fixture, prefix, slot);
        guard.arm(&mut fixture.memory);
        let mut actual = snapshot.trace[0].clone();
        let stop = fixture.execute(&code, &mut actual);
        guard.restore(&mut fixture.memory, &mut snapshot.memory);
        assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
        assert_eq!(actual, snapshot.after);
        assert_eq!(fixture.bytes(), snapshot.memory);
        return;
    }
    let case = if matches!(protection, FaultPage::ReadOnly) {
        FaultCase::write(slot as usize, page as usize, probe.width, probe.name)
    } else {
        FaultCase::load_at(
            slot as usize,
            page as usize,
            probe.width,
            protection,
            probe.name,
        )
    };
    let mut ready = None;
    let (guard, _, mut actual, memory) = fixture.run_guarded_fault(&code, case, |fixture| {
        let snapshot = probe.snapshot(fixture, prefix, slot);
        ready = snapshot.trace.last().cloned();
        (snapshot.trace[0].clone(), snapshot.memory)
    });
    let ready = ready.unwrap();
    assert_eq!(
        actual, ready,
        "{} prefix={prefix} {protection:?}",
        probe.name
    );
    if matches!(probe.effect, Effect::Store) {
        let complete = probe.memory_after(&ready, slot, &memory);
        guard.check_plain_store(&memory, &complete, &fixture.bytes(), probe.name);
    } else {
        assert_eq!(fixture.bytes(), memory, "{} changed memory", probe.name);
    }
    let input = vector(9, 0x81);
    fixture.write_bytes(slot as usize, &input);
    let expected_memory = probe.memory_after(&ready, slot, &fixture.bytes());
    let resume = fixture.publish(Fixture::artifact(ready.pc, probe.bytes, target));
    assert_eq!(
        fixture.execute(&resume, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual, probe.apply(&ready, input));
    assert_eq!(fixture.bytes(), expected_memory);
}

#[test]
fn movd_at_the_end_of_a_readable_page_never_reads_the_next_four_bytes() {
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(PC, &[0x66, 0x0f, 0x6e, 0x13]);
    let page = fixture.memory.page_size();
    let guard_page = 0x8000usize;
    let slot = guard_page - 4;
    fixture.write_bytes(slot, &[1, 2, 3, 4]);
    fixture
        .memory
        .protect(guard_page, page, libc::PROT_NONE)
        .unwrap();
    let mut actual = state(&fixture);
    actual.gpr[3] = slot as u64;
    let mut expected = finish(&actual, 4);
    expected.q[2] = [0; 16];
    expected.q[2][..4].copy_from_slice(&[1, 2, 3, 4]);
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual, expected);
}

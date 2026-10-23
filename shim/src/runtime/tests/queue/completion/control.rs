use super::*;
use crate::runtime::{ExecutionThread, tests::executable};

#[test]
fn local_pause_and_stop_never_consume_a_real_context_interrupt() {
    if Fixture::child(
        "completion::control::local_pause_and_stop_never_consume_a_real_context_interrupt",
    ) {
        return;
    }
    for stopping in [false, true] {
        let fixture = Fixture::new();
        {
            let queue = fixture.queue().unwrap();
            let control = RunControl::default();
            let code = executable(Isa::A64, &0xd400_0001u32.to_le_bytes());
            let mut input = Fixture::frame(0x71c4);
            input.pc = code.artifact().source().start();
            fixture.peer.seed(2, &input);
            fixture
                .peer
                .tc_word(2, THREAD_CONTEXT_INTERRUPT_OFFSET)
                .store(1, Ordering::Release);
            fixture.peer.enqueue(2);
            let mut worker = fixture.thread(&queue, 1).unwrap();
            let suspension = control.suspend(|| Ok(())).unwrap();
            // 队列仍须取得真实 token；PAUSE 只拦截 native 入场，不能冒充 STOP。
            let mut context = worker.wait(&control).unwrap().unwrap();
            let mut execution = ExecutionThread::new().unwrap();
            if stopping {
                control.request_stop().unwrap();
            }
            let base = fixture.space.lock().unwrap().window_base().unwrap();
            assert_eq!(
                unsafe { context.execute(&mut execution, &code, base, &control, None) }.unwrap(),
                Stop::Interrupted
            );
            assert_eq!(context.frame(), &input);
            assert_eq!(
                fixture
                    .peer
                    .tc_word(2, THREAD_CONTEXT_INTERRUPT_OFFSET)
                    .load(Ordering::Acquire),
                1
            );
            suspension.resume().unwrap();
            assert_eq!(control.is_stopping(), stopping);
            let event = if stopping {
                assert_eq!(
                    unsafe { context.execute(&mut execution, &code, base, &control, None) }
                        .unwrap(),
                    Stop::Interrupted
                );
                context.take_interrupt().unwrap()
            } else {
                let _permit = control.enter().unwrap().unwrap();
                unsafe { context.execute(&mut execution, &code, base, &control, None) }.unwrap()
            };
            assert!(matches!(event, Stop::Fault(ref fault) if fault.signal() == libc::SIGCHLD));
            assert_eq!(context.frame(), &input);
            context.complete(event).unwrap();
            assert_eq!(fixture.peer.read_frame(2), input);
            fixture.peer.counts(1, 0, 0);
            drop(worker);
            fixture.peer.counts(0, 0, 0);
        }
        drop(fixture);
    }
    Fixture::complete();
}

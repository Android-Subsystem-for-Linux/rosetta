use super::layout::{Layout, STUB};
use shim::runtime::{
    ExecutionThread, RunControl, Stop,
    queue::{Queue, Thread},
};
use std::{
    io::{self, Read, Write},
    sync::mpsc,
    thread,
    time::Duration,
};

pub(super) fn run() -> io::Result<()> {
    let layout = Layout::parse()?;
    let (mut space, resource, code) = layout.prepare()?;
    let queue = unsafe {
        Queue::new(
            &mut space,
            STUB + layout.queue,
            STUB + layout.contexts,
            &resource,
            1,
        )
    }?;
    let base = space.window_base()?;
    let stop = RunControl::default();
    thread::scope(|scope| -> io::Result<()> {
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let inputs = (&queue, &mut space, &resource, &code, &layout, &stop);
        let worker = scope.spawn(move || {
            let (queue, space, resource, code, layout, stop) = inputs;
            let result = (|| -> io::Result<()> {
                let mut execution = ExecutionThread::new()?;
                let mut consumer =
                    unsafe { Thread::new(queue, space, STUB + layout.message, 7, resource) }?;
                ready_tx.send(()).map_err(io::Error::other)?;
                while let Some(mut context) = consumer.wait(stop)? {
                    loop {
                        let Some(permit) = stop.enter()? else {
                            return Ok(());
                        };
                        let event =
                            unsafe { context.execute(&mut execution, code, base, stop, None) }?;
                        drop(permit);
                        if event == Stop::Interrupted {
                            continue;
                        }
                        context.complete(event)?;
                        break;
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                // 诊断worker的致命错误须立即成为真实进程死亡；不让主线程
                // 阻塞stdin，留下Go等待到deadline，也不提前Drop活跃映射。
                eprintln!("queue peer worker failed: {error}");
                std::process::exit(87);
            }
        });
        ready_rx.recv().map_err(io::Error::other)?;
        let input = (|| {
            writeln!(io::stdout(), "READY")?;
            io::stdout().flush()?;
            io::stdin().read_to_end(&mut Vec::new())
        })();
        while !worker.is_finished() {
            if let Err(error) = queue.wake_for_shutdown(&stop) {
                eprintln!("queue peer cancellation failed: {error}");
                std::process::exit(86);
            }
            thread::sleep(Duration::from_millis(1));
        }
        worker
            .join()
            .map_err(|_| io::Error::other("queue peer worker panicked"))?;
        input?;
        Ok(())
    })
}

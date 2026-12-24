use super::layout::{Layout, STUB};
use shim::runtime::{
    ExecutionThread, RunControl, Stop,
    protocol::{DispatchQueue, Thread},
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
        DispatchQueue::new(
            &mut space,
            STUB + layout.queue,
            STUB + layout.contexts,
            &resource,
            400,
        )
    }?;
    let base = space.window_base()?;
    let stop = RunControl::default();
    thread::scope(|scope| -> io::Result<()> {
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let inputs = (&queue, &code, &stop);
        let worker = scope.spawn(move || {
            let (queue, code, stop) = inputs;
            let result = (|| -> io::Result<()> {
                let mut execution = ExecutionThread::new()?;
                let mut consumer = Thread::new(queue, 7);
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
                        context.complete(event, stop)?;
                        break;
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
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
        stop.request_stop()?;
        while !worker.is_finished() {
            if let Err(error) = queue.wake_for_shutdown() {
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

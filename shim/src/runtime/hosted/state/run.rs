use super::source::Entry;
use super::*;
use crate::{
    ir::{ExitKind, Register},
    runtime::{ExecutionThread, Stop, queue::Thread},
};

impl State {
    pub(in super::super) fn run(
        &self,
        thread: &mut Thread<'_>,
        execution: &mut ExecutionThread,
    ) -> io::Result<()> {
        while let Some(mut context) = thread.wait(&self.control)? {
            loop {
                let Some(permit) = self.control.enter()? else {
                    return Ok(());
                };
                let stop = match self.entry(execution, context.frame().pc) {
                    Ok(entry @ (Entry::Retry | Entry::Changed(_) | Entry::Full)) => {
                        match context.poll_interrupt(execution, &self.control)? {
                            Some(stop) => stop,
                            None => {
                                drop(permit);
                                match entry {
                                    Entry::Changed(pc) => self.refresh_instruction(pc)?,
                                    Entry::Full => self.flush_code()?,
                                    _ => {}
                                }
                                continue;
                            }
                        }
                    }
                    Ok(Entry::Code(code, base, native)) => {
                        unsafe { context.execute(execution, &code, base, &self.control, Some(&native)) }
                            .inspect_err(|error| log::error!("hosted execution failed before context release: cid={} pc={:#x} syscall={} error={error:?}", context.id(), context.frame().pc, context.frame().gpr[8]))?
                    }
                    Ok(Entry::Event(stop)) => context
                        .poll_interrupt(execution, &self.control)?
                        .unwrap_or(stop),
                    Err(error) => match context.poll_interrupt(execution, &self.control)? {
                        Some(stop) => stop,
                        None => {
                            log::error!("hosted source failed before context release: cid={} pc={:#x} syscall={} error={error:?}", context.id(), context.frame().pc, context.frame().gpr[8]);
                            return Err(error);
                        }
                    },
                };
                drop(permit);
                match stop {
                    Stop::Boundary(ExitKind::Syscall) | Stop::Fault(_) => {
                        context.complete(stop)?;
                        break;
                    }
                    Stop::Interrupted => {
                        // 冷取码回退也可被内部通知打断；先确认，再检查权威状态。
                        if let Some(stop @ Stop::Fault(_)) =
                            context.poll_interrupt(execution, &self.control)?
                        {
                            context.complete(stop)?;
                            break;
                        }
                    }
                    Stop::Boundary(ExitKind::CacheInvalidate { address }) => {
                        let address = match address {
                            Register::Gpr(index @ 0..=30) => context.frame().gpr[index as usize],
                            Register::Zero => 0,
                            _ => {
                                return Err(io::Error::other("invalid cache maintenance register"));
                            }
                        };
                        self.invalidate_instruction(address)?;
                    }
                    Stop::Boundary(ExitKind::UnsupportedInstruction) => {
                        let pc = context.frame().pc;
                        let word = self
                            .space
                            .lock()
                            .expect("hosted address space poisoned")
                            .read_code(pc, 4)?;
                        let error = io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!("unimplemented instruction reached at {pc:#x}: {word:02x?}"),
                        );
                        log::error!(
                            "hosted instruction failed before context release: cid={} pc={:#x} error={error}",
                            context.id(),
                            context.frame().pc
                        );
                        return Err(error);
                    }
                    Stop::Boundary(_) => (),
                }
            }
        }
        Ok(())
    }
}

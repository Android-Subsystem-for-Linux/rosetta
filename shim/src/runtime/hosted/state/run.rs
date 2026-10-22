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
                    Ok(entry @ (Entry::Retry | Entry::Changed(_))) => {
                        match context.poll_interrupt(execution, &self.control)? {
                            Some(stop) => stop,
                            None => {
                                drop(permit);
                                if let Entry::Changed(pc) = entry {
                                    self.refresh_instruction(pc)?;
                                }
                                continue;
                            }
                        }
                    }
                    Ok(Entry::Code(code, base)) => {
                        unsafe { context.execute(execution, &code, base, &self.control) }?
                    }
                    Ok(Entry::Event(stop)) => context
                        .poll_interrupt(execution, &self.control)?
                        .unwrap_or(stop),
                    Err(error) => match context.poll_interrupt(execution, &self.control)? {
                        Some(stop) => stop,
                        None => return Err(error),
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
                    Stop::Boundary(_) => (),
                }
            }
        }
        Ok(())
    }
}

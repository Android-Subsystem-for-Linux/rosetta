//! 只拥有本次启动的 tracee、真实控制 pipe 与 metadata 通道。
use super::*;
use std::{
    fs::File,
    process::{Child, ExitStatus},
};

mod completion;
mod wait;

pub(super) struct Process {
    child: Child,
    pub control: OwnedFd,
    metadata: File,
    pub tid: Option<i32>,
    reaped: bool,
    attached: bool,
    status: Option<ExitStatus>,
    deadline: Instant,
    pub log: String,
    case: Case,
}

impl Process {
    pub fn spawn(case: Case) -> io::Result<Self> {
        let spawned = crate::runtime::tests::tracee_spawn::spawn(
            HELPER,
            (CHILD, &case.key()),
            PARENT,
            CONTROL,
            METADATA,
        )?;
        Ok(Self {
            child: spawned.child,
            control: spawned.control,
            metadata: spawned.metadata,
            tid: None,
            reaped: false,
            attached: false,
            status: None,
            deadline: Instant::now() + Duration::from_secs(20),
            log: format!("case={case:?}\n"),
            case,
        })
    }

    pub fn id(&self) -> i32 {
        self.child.id().try_into().unwrap()
    }

    pub fn check_deadline(&self) -> io::Result<()> {
        if Instant::now() < self.deadline {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "owned native-control trace deadline",
            ))
        }
    }

    pub fn capture(&self, result: &str) {
        self.case.capture(
            &format!("trace-{}.txt", self.id()),
            format!("outcome={result}\n{}", self.log),
        );
    }
}

//! 真正的 P2P 对端验证；故障由反向 RPC 的对端行为触发。

mod backpressure;
mod lifecycle;
mod rpc;

use super::*;
use std::{future::Future, os::unix::net::UnixStream, sync::Mutex};

#[derive(Clone, Copy)]
enum Reply {
    Accept,
    Reject,
    Hold,
}

struct Sentry {
    frames: Arc<Mutex<Vec<[u32; 3]>>>,
    reply: Reply,
}

#[zbus::interface(name = "com.github.rosetta.SentryControl")]
impl Sentry {
    async fn fd_snapshot(
        &self,
        soft_limit: u32,
        open_count: u32,
        reserve: u32,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        self.frames
            .lock()
            .unwrap()
            .push([soft_limit, open_count, reserve]);
        match self.reply {
            Reply::Accept => Ok(()),
            Reply::Reject => Err(zbus::fdo::Error::Failed("injected rejection".into())),
            Reply::Hold => {
                connection.closed().await;
                Err(zbus::fdo::Error::Failed("connection closed".into()))
            }
        }
    }
}

struct Pair {
    server: ControlServer,
    client: zbus::Connection,
    frames: Arc<Mutex<Vec<[u32; 3]>>>,
    mappings: Arc<Table>,
}

impl Pair {
    async fn new(reply: Reply) -> Self {
        Self::with_process_name(reply, None).await
    }

    async fn with_process_name(
        reply: Reply,
        process_name: Option<Arc<dyn ProcessNameSetter>>,
    ) -> Self {
        let (server, client) = UnixStream::pair().unwrap();
        let frames = Arc::new(Mutex::new(Vec::new()));
        let mappings = Arc::new(Table::default());
        let client = zbus::connection::Builder::unix_stream(client)
            .p2p()
            .auth_mechanism(zbus::connection::AuthMechanism::External)
            .serve_at(
                "/com/github/rosetta/Sentry",
                Sentry {
                    frames: Arc::clone(&frames),
                    reply,
                },
            );
        let (server, client) = futures_lite::future::zip(
            ControlServer::start(
                server.into(),
                rustix::process::getuid().as_raw(),
                Arc::clone(&mappings),
                process_name,
            )
            .unwrap(),
            client.build(),
        )
        .await;
        Self {
            server: server.unwrap(),
            client: client.unwrap(),
            frames,
            mappings,
        }
    }

    async fn first_frame(frames: &Mutex<Vec<[u32; 3]>>) -> [u32; 3] {
        loop {
            if let Some(frame) = frames.lock().unwrap().first().copied() {
                return frame;
            }
            Self::sleep(Duration::from_millis(1)).await;
        }
    }

    /// 在 zruntime 上运行一个有总时限的控制测试。
    fn run<F: Future>(future: F) -> F::Output {
        zruntime::block_on(async {
            zruntime::SharedRuntime::current()
                .unwrap()
                .timeout(Duration::from_secs(10), future)
                .await
                .expect("control test deadline exceeded")
        })
    }

    async fn sleep(duration: Duration) {
        zruntime::SharedRuntime::current()
            .unwrap()
            .sleep(duration)
            .await;
    }
}

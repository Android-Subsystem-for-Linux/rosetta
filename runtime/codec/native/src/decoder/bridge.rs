//! Coroutine-native command bridge between Rust's `CodecServer` and Kotlin's `VideoDecoderHost`,
//! backed by [`asl_media::command_bridge::CommandBridge`].

use asl_media::command_bridge::CommandBridge;

use crate::protocol::NativeVideoCodec;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Enum))]
pub enum NativeVideoCommand {
    Create {
        request_id: u64,
        decoder_id: u64,
        codec: NativeVideoCodec,
        width: i32,
        height: i32,
        surface_window: u64,
    },
    FeedInput {
        decoder_id: u64,
        generation: u64,
        mc_index: i32,
    },
    ReleaseOutput {
        decoder_id: u64,
        generation: u64,
        mc_index: i32,
        render: bool,
    },
    Flush {
        request_id: u64,
        decoder_id: u64,
        generation: u64,
    },
    Destroy {
        request_id: u64,
        decoder_id: u64,
    },
}

pub struct VideoCommandBridge(CommandBridge<NativeVideoCommand, Result<(), String>>);

impl Default for VideoCommandBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoCommandBridge {
    pub fn new() -> Self {
        Self(CommandBridge::new())
    }

    pub fn send(&self, cmd: NativeVideoCommand) {
        self.0.send(cmd);
    }

    pub async fn request(
        &self,
        make_cmd: impl FnOnce(u64) -> NativeVideoCommand,
    ) -> Result<(), String> {
        self.0
            .request(make_cmd)
            .await
            .unwrap_or_else(|| Err("video host closed before completing command".to_owned()))
    }

    pub fn complete(&self, request_id: u64, error: Option<String>) {
        self.0.complete(
            request_id,
            match error {
                None => Ok(()),
                Some(msg) => Err(msg),
            },
        );
    }

    pub async fn next(&self) -> Option<NativeVideoCommand> {
        self.0.next().await
    }

    pub fn close(&self) {
        self.0.close();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn request_completes_ok_and_error() {
        let bridge = Arc::new(VideoCommandBridge::new());
        let b_req = Arc::clone(&bridge);
        let ok_task = tokio::spawn(async move {
            b_req
                .request(|request_id| NativeVideoCommand::Create {
                    request_id,
                    decoder_id: 7,
                    codec: NativeVideoCodec::H264,
                    width: 1920,
                    height: 1080,
                    surface_window: 0x1234,
                })
                .await
        });

        let cmd = bridge.next().await.expect("Create command");
        let NativeVideoCommand::Create {
            request_id,
            decoder_id,
            ..
        } = cmd
        else {
            panic!("unexpected command: {cmd:?}");
        };
        assert_eq!(decoder_id, 7);
        bridge.complete(request_id, None);
        assert_eq!(ok_task.await.unwrap(), Ok(()));

        let b_err = Arc::clone(&bridge);
        let err_task = tokio::spawn(async move {
            b_err
                .request(|request_id| NativeVideoCommand::Flush {
                    request_id,
                    decoder_id: 7,
                    generation: 2,
                })
                .await
        });
        let NativeVideoCommand::Flush { request_id, .. } = bridge.next().await.unwrap() else {
            panic!("expected Flush");
        };
        bridge.complete(request_id, Some("codec died".to_owned()));
        assert_eq!(err_task.await.unwrap(), Err("codec died".to_owned()));
    }
}

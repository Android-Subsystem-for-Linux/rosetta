//! Per-client `<dataDir>/run/codec/video` `SOCK_SEQPACKET` async loop, top-level opcode routing,
//! and cross-process persistent AHB pool brokering (`ATTACH_AHB_*`, `LEASE_FRAME`).

use std::collections::HashMap;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asl_media::ahb_pool::{AhbPoolReceiver, AndroidAhbTransport};
use asl_media::async_seqpacket::{
    AsyncSeqpacketListener, peer_owner_id, recv_packet_async, register_fd, send_packet_async,
};
use asl_ndk_compat::ahb::OwnedAhb;
use log::warn;
use tokio::io::Interest;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use zerocopy::FromBytes;

use crate::ahb_inbox::AhbFrameInbox;
use crate::decoder::bridge::VideoCommandBridge;
use crate::decoder::instance::DecoderInstance;
use crate::encoder::instance::EncoderInstance;
use crate::protocol::{
    NativeVideoCodecCap, NativeVideoEncoderCap, VIDEO_CMD_ATTACH_AHB_CONSUMER,
    VIDEO_CMD_ATTACH_AHB_PRODUCER, VIDEO_CMD_CREATE, VIDEO_CMD_DESTROY, VIDEO_CMD_DRAIN,
    VIDEO_CMD_FLUSH, VIDEO_CMD_LEASE_FRAME, VIDEO_CMD_QUERY_CAPS, VIDEO_CMD_QUEUE_CAPTURE,
    VIDEO_CMD_QUEUE_INPUT, VIDEO_CMD_READ_FRAME, VIDEO_CMD_RELEASE_CAPTURE, VIDEO_ENC_CMD_CREATE,
    VIDEO_ENC_CMD_DESTROY, VIDEO_ENC_CMD_DRAIN, VIDEO_ENC_CMD_FLUSH, VIDEO_ENC_CMD_QUERY_CAPS,
    VIDEO_ENC_CMD_QUEUE_CAPTURE, VIDEO_ENC_CMD_QUEUE_INPUT, VIDEO_ENC_CMD_REGISTER_CAPTURE_SLOT,
    VIDEO_ENC_CMD_REGISTER_OUTPUT_SLOT, VIDEO_ENC_CMD_SET_PARAMS, VideoLeaseFrameReq,
    VideoMsgHeader, encode_resp_lease_frame, encode_resp_ok, encode_resp_peer_id,
};
use crate::quota::InstanceQuota;
use crate::server::OutboundPacket;
use crate::store::{AhbLeaseBroker, LocalFrameStore};

use super::decoder_ops::{destroy_decoder, dispatch_decoder_cmd};
use super::encoder_ops::{destroy_encoder, dispatch_encoder_cmd};

pub(super) struct ServerShared {
    pub decoder_caps: Arc<Vec<NativeVideoCodecCap>>,
    pub encoder_caps: Arc<Vec<NativeVideoEncoderCap>>,
    pub next_id: AtomicU64,
    pub decoders: Arc<Mutex<HashMap<u64, Arc<DecoderInstance>>>>,
    pub encoders: Arc<Mutex<HashMap<u64, Arc<EncoderInstance>>>>,
    pub frame_store: Arc<LocalFrameStore>,
    pub ahb_broker: Arc<AhbLeaseBroker<AndroidAhbTransport>>,
    pub ahb_receiver: Arc<AhbPoolReceiver<AndroidAhbTransport>>,
    pub ahb_inbox: Arc<AhbFrameInbox<OwnedAhb>>,
    pub bridge: Arc<VideoCommandBridge>,
    pub quota: Arc<InstanceQuota>,
}

pub(super) struct ClientState {
    pub owner_id: u64,
    pub out_tx: mpsc::UnboundedSender<OutboundPacket>,
    pub active_decoder: Option<Arc<DecoderInstance>>,
    pub active_encoder: Option<Arc<EncoderInstance>>,
}

pub(super) fn send_reply(out_tx: &mpsc::UnboundedSender<OutboundPacket>, payload: &[u8]) {
    let _ = out_tx.send(OutboundPacket {
        payload: payload.to_vec(),
        fds: Vec::new(),
    });
}

pub(super) async fn accept_loop(
    listener: OwnedFd,
    mut stop_rx: watch::Receiver<bool>,
    shared: Arc<ServerShared>,
) {
    let async_listener = match AsyncSeqpacketListener::new(listener) {
        Ok(fd) => fd,
        Err(err) => {
            warn!("codec AsyncFd(listener) failed: {err}");
            return;
        }
    };
    let mut clients = JoinSet::new();
    let mut conn_seq: u64 = 1;

    while !*stop_rx.borrow() {
        tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            Some(_) = clients.join_next(), if !clients.is_empty() => {}
            accepted = async_listener.accept_next() => match accepted {
                Ok(client_fd) => {
                    let fallback_id = conn_seq;
                    conn_seq = conn_seq.wrapping_add(1);
                    let stop_c = stop_rx.clone();
                    let shared_c = Arc::clone(&shared);
                    clients.spawn(async move {
                        serve_client(client_fd, fallback_id, stop_c, shared_c).await;
                    });
                }
                Err(err) => {
                    warn!("codec accept failed: {err}");
                    break;
                }
            }
        }
    }

    while clients.join_next().await.is_some() {}
}

async fn serve_client(
    conn: OwnedFd,
    fallback_conn_id: u64,
    mut stop_rx: watch::Receiver<bool>,
    shared: Arc<ServerShared>,
) {
    let _conn_permit = shared.quota.acquire_connection();
    let owner_id = peer_owner_id(conn.as_fd(), fallback_conn_id);
    let async_conn = match register_fd(conn, Interest::READABLE | Interest::WRITABLE) {
        Ok(fd) => Arc::new(fd),
        Err(err) => {
            warn!("codec AsyncFd(client) failed: {err}");
            return;
        }
    };
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<OutboundPacket>();
    let writer_conn = Arc::clone(&async_conn);
    let mut writer_stop = stop_rx.clone();
    let mut writer_task = tokio::spawn(async move {
        loop {
            let next = tokio::select! {
                biased;
                _ = writer_stop.changed() => break,
                next = out_rx.recv() => next,
            };
            let Some(pkt) = next else { break };
            let borrowed: Vec<BorrowedFd<'_>> = pkt.fds.iter().map(OwnedFd::as_fd).collect();
            if let Err(err) = send_packet_async(&writer_conn, &pkt.payload, &borrowed).await {
                warn!("codec writer send_packet_async failed: {err}");
                break;
            }
        }
    });

    let mut client = ClientState {
        owner_id,
        out_tx,
        active_decoder: None,
        active_encoder: None,
    };
    let mut buf = [0u8; 4096];

    while let Some((nbytes, fds)) = recv_packet_async(&async_conn, &mut stop_rx, &mut buf).await {
        let data = &buf[..nbytes];
        let Ok((hdr, _)) = VideoMsgHeader::read_from_prefix(data) else {
            break;
        };
        dispatch_command(hdr.opcode, hdr.seq, data, fds, &shared, &mut client).await;
    }

    if let Some(dec) = client.active_decoder.take() {
        destroy_decoder(&dec, &shared).await;
    }
    if let Some(enc) = client.active_encoder.take() {
        destroy_encoder(&enc, &shared).await;
    }
    drop(client.out_tx);
    if tokio::time::timeout(Duration::from_secs(1), &mut writer_task)
        .await
        .is_err()
    {
        writer_task.abort();
        let _ = writer_task.await;
    }
}

async fn dispatch_command(
    opcode: u32,
    seq: u32,
    data: &[u8],
    fds: Vec<OwnedFd>,
    shared: &Arc<ServerShared>,
    client: &mut ClientState,
) {
    match opcode {
        VIDEO_CMD_QUERY_CAPS
        | VIDEO_CMD_CREATE
        | VIDEO_CMD_QUEUE_INPUT
        | VIDEO_CMD_QUEUE_CAPTURE
        | VIDEO_CMD_RELEASE_CAPTURE
        | VIDEO_CMD_FLUSH
        | VIDEO_CMD_DRAIN
        | VIDEO_CMD_READ_FRAME
        | VIDEO_CMD_DESTROY => dispatch_decoder_cmd(opcode, seq, data, fds, shared, client).await,

        VIDEO_CMD_ATTACH_AHB_CONSUMER | VIDEO_CMD_LEASE_FRAME | VIDEO_CMD_ATTACH_AHB_PRODUCER => {
            dispatch_ahb_cmd(opcode, seq, data, fds, shared, &client.out_tx);
        }

        VIDEO_ENC_CMD_QUERY_CAPS
        | VIDEO_ENC_CMD_CREATE
        | VIDEO_ENC_CMD_REGISTER_OUTPUT_SLOT
        | VIDEO_ENC_CMD_REGISTER_CAPTURE_SLOT
        | VIDEO_ENC_CMD_QUEUE_INPUT
        | VIDEO_ENC_CMD_QUEUE_CAPTURE
        | VIDEO_ENC_CMD_SET_PARAMS
        | VIDEO_ENC_CMD_DRAIN
        | VIDEO_ENC_CMD_FLUSH
        | VIDEO_ENC_CMD_DESTROY => {
            dispatch_encoder_cmd(opcode, seq, data, fds, shared, client).await;
        }

        _ => send_reply(&client.out_tx, &encode_resp_ok(seq, -libc::EINVAL)),
    }
}

fn dispatch_ahb_cmd(
    opcode: u32,
    seq: u32,
    data: &[u8],
    mut fds: Vec<OwnedFd>,
    shared: &ServerShared,
    out_tx: &mpsc::UnboundedSender<OutboundPacket>,
) {
    match opcode {
        VIDEO_CMD_ATTACH_AHB_CONSUMER => {
            if fds.len() != 2 {
                send_reply(out_tx, &encode_resp_peer_id(seq, -libc::EINVAL, 0));
                return;
            }
            let side_fd = fds.remove(1);
            let ctrl_fd = fds.remove(0);
            match shared.ahb_broker.add_peer(ctrl_fd, side_fd) {
                Ok(peer_id) => send_reply(out_tx, &encode_resp_peer_id(seq, 0, peer_id)),
                Err(err) => {
                    warn!("codec attach AHB consumer failed: {err}");
                    send_reply(out_tx, &encode_resp_peer_id(seq, -libc::EIO, 0));
                }
            }
        }
        VIDEO_CMD_ATTACH_AHB_PRODUCER => {
            if fds.len() != 2 {
                send_reply(out_tx, &encode_resp_peer_id(seq, -libc::EINVAL, 0));
                return;
            }
            let side_fd = fds.remove(1);
            let ctrl_fd = fds.remove(0);
            match shared.ahb_receiver.add_peer(ctrl_fd, side_fd) {
                Ok(chan_id) => send_reply(out_tx, &encode_resp_peer_id(seq, 0, chan_id)),
                Err(err) => {
                    warn!("codec attach AHB producer failed: {err}");
                    send_reply(out_tx, &encode_resp_peer_id(seq, -libc::EIO, 0));
                }
            }
        }
        VIDEO_CMD_LEASE_FRAME => {
            let Ok((req, _)) = VideoLeaseFrameReq::read_from_prefix(data) else {
                send_reply(
                    out_tx,
                    &encode_resp_lease_frame(seq, -libc::EINVAL, 0, 0, 0),
                );
                return;
            };
            let Some(frame) = shared.frame_store.get(req.frame_handle) else {
                send_reply(
                    out_tx,
                    &encode_resp_lease_frame(seq, -libc::ENOENT, 0, 0, 0),
                );
                return;
            };
            match shared.ahb_broker.lease_frame(req.peer_id, &frame) {
                Ok((pool_id, buf_id, generation)) => {
                    send_reply(
                        out_tx,
                        &encode_resp_lease_frame(seq, 0, pool_id, buf_id, generation),
                    );
                }
                Err(errno) => {
                    send_reply(out_tx, &encode_resp_lease_frame(seq, errno, 0, 0, 0));
                }
            }
        }
        _ => send_reply(out_tx, &encode_resp_ok(seq, -libc::EINVAL)),
    }
}

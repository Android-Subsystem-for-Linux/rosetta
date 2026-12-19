//! Per-client `<dataDir>/run/camera/camera` `SOCK_SEQPACKET` async connection loop and command
//! dispatch matching `contracts/abi/camera`.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Arc;

use asl_abi_camera::{
    CAM_CMD_ATTACH_AHB_CONSUMER, CAM_CMD_LEASE_SLOT, CAM_CMD_LIST_CAMERAS, CAM_CMD_QUEUE_SLOT,
    CAM_CMD_REGISTER_SLOT, CAM_CMD_START_STREAM, CAM_CMD_STOP_STREAM, CamLeaseSlotReq,
    CamMsgHeader, CamRegisterSlotReq, CamSlotReq, CamStartStreamReq,
};
use asl_media::ahb_pool::AhbTransport;
use asl_media::async_seqpacket::{
    AsyncSeqpacketListener, recv_packet_async, register_fd, send_packet_async,
};
use log::warn;
use tokio::io::Interest;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use zerocopy::FromBytes;

use crate::client::ClientStream;
use crate::protocol::{
    LINUX_EBUSY, LINUX_EINVAL, LINUX_ENOENT, LINUX_EOPNOTSUPP, encode_list_cameras,
    encode_resp_lease, encode_resp_ok, encode_resp_peer_id,
};
use crate::server::{ClientStartParams, ServerShared};

const MAX_RECV_PACKET_BYTES: usize = 4096;

pub(crate) struct OutboundPacket {
    pub(crate) payload: Vec<u8>,
    pub(crate) fds: Vec<OwnedFd>,
}

pub(crate) async fn accept_loop<T: AhbTransport>(
    listener: OwnedFd,
    mut stop_rx: watch::Receiver<bool>,
    shared: Arc<ServerShared<T>>,
) {
    let async_listener = match AsyncSeqpacketListener::new(listener) {
        Ok(fd) => fd,
        Err(err) => {
            warn!("camera AsyncFd(listener) failed: {err}");
            return;
        }
    };
    let mut clients = JoinSet::new();

    while !*stop_rx.borrow() {
        tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            Some(_) = clients.join_next(), if !clients.is_empty() => {}
            accepted = async_listener.accept_next() => {
                match accepted {
                    Ok(client_fd) => {
                        let stop_c = stop_rx.clone();
                        let shared_c = Arc::clone(&shared);
                        clients.spawn(async move {
                            serve_client(client_fd, stop_c, shared_c).await;
                        });
                    }
                    Err(err) => {
                        warn!("camera accept failed: {err}");
                        break;
                    }
                }
            }
        }
    }

    while clients.join_next().await.is_some() {}
}

async fn serve_client<T: AhbTransport>(
    conn: OwnedFd,
    mut stop_rx: watch::Receiver<bool>,
    shared: Arc<ServerShared<T>>,
) {
    let async_conn = match register_fd(conn, Interest::READABLE | Interest::WRITABLE) {
        Ok(fd) => Arc::new(fd),
        Err(err) => {
            warn!("camera AsyncFd(client) failed: {err}");
            return;
        }
    };
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<OutboundPacket>();
    let writer_conn = Arc::clone(&async_conn);
    let mut writer_stop = stop_rx.clone();
    let writer_task = tokio::spawn(async move {
        loop {
            let next = tokio::select! {
                biased;
                _ = writer_stop.changed() => break,
                next = out_rx.recv() => next,
            };
            let Some(pkt) = next else { break };
            let borrowed: Vec<BorrowedFd<'_>> = pkt.fds.iter().map(OwnedFd::as_fd).collect();
            if let Err(err) = send_packet_async(&writer_conn, &pkt.payload, &borrowed).await {
                warn!("camera writer send_packet_async failed: {err}");
                break;
            }
        }
    });

    let client_id = shared.alloc_client_id();
    let mut active_stream: Option<Arc<ClientStream<T>>> = None;
    let mut recv_buf = vec![0u8; MAX_RECV_PACKET_BYTES];

    while let Some((n, fds)) = recv_packet_async(&async_conn, &mut stop_rx, &mut recv_buf).await {
        handle_packet(
            &shared,
            client_id,
            &mut active_stream,
            &out_tx,
            &recv_buf[..n],
            fds,
        )
        .await;
    }

    if let Some(stream) = active_stream.take() {
        shared.stop_client_stream(&stream).await;
    }
    drop(out_tx);
    let _ = writer_task.await;
}

async fn handle_packet<T: AhbTransport>(
    shared: &Arc<ServerShared<T>>,
    client_id: u64,
    active_stream: &mut Option<Arc<ClientStream<T>>>,
    out_tx: &mpsc::UnboundedSender<OutboundPacket>,
    msg: &[u8],
    fds: Vec<OwnedFd>,
) {
    let Ok((hdr, _)) = CamMsgHeader::read_from_prefix(msg) else {
        return;
    };
    match hdr.opcode {
        CAM_CMD_LIST_CAMERAS => {
            send_payload(out_tx, encode_list_cameras(hdr.seq, &shared.devices));
        }
        CAM_CMD_ATTACH_AHB_CONSUMER => {
            handle_attach_ahb_consumer(shared, out_tx, hdr.seq, fds);
        }
        CAM_CMD_START_STREAM => {
            handle_start_stream(shared, client_id, active_stream, out_tx, msg, hdr.seq).await;
        }
        CAM_CMD_REGISTER_SLOT => {
            handle_register_slot(active_stream.as_deref(), out_tx, msg, hdr.seq, fds);
        }
        CAM_CMD_QUEUE_SLOT => {
            if let Ok((req, _)) = CamSlotReq::read_from_prefix(msg)
                && let Some(stream) = active_stream.as_deref()
            {
                stream.queue_slot(req.slot_index);
            }
        }
        CAM_CMD_LEASE_SLOT => {
            handle_lease_slot(shared, active_stream.as_deref(), out_tx, msg, hdr.seq);
        }
        CAM_CMD_STOP_STREAM => {
            if let Some(stream) = active_stream.take() {
                shared.stop_client_stream(&stream).await;
            }
            send_payload(out_tx, encode_resp_ok(hdr.seq, 0));
        }
        _ => {
            send_payload(out_tx, encode_resp_ok(hdr.seq, -LINUX_EOPNOTSUPP));
        }
    }
}

fn handle_attach_ahb_consumer<T: AhbTransport>(
    shared: &ServerShared<T>,
    out_tx: &mpsc::UnboundedSender<OutboundPacket>,
    seq: u32,
    mut fds: Vec<OwnedFd>,
) {
    if fds.len() != 2 {
        send_payload(out_tx, encode_resp_peer_id(seq, -LINUX_EINVAL, 0));
        return;
    }
    let side_fd = fds.pop().expect("verified len == 2");
    let ctrl_fd = fds.pop().expect("verified len == 2");
    match shared.attach_ahb_consumer(ctrl_fd, side_fd) {
        Ok(peer_id) => send_payload(out_tx, encode_resp_peer_id(seq, 0, peer_id)),
        Err(status) => send_payload(out_tx, encode_resp_peer_id(seq, status, 0)),
    }
}

async fn handle_start_stream<T: AhbTransport>(
    shared: &Arc<ServerShared<T>>,
    client_id: u64,
    active_stream: &mut Option<Arc<ClientStream<T>>>,
    out_tx: &mpsc::UnboundedSender<OutboundPacket>,
    msg: &[u8],
    seq: u32,
) {
    let Ok((req, _)) = CamStartStreamReq::read_from_prefix(msg) else {
        send_payload(out_tx, encode_resp_ok(seq, -LINUX_EINVAL));
        return;
    };
    if active_stream.is_some() {
        send_payload(out_tx, encode_resp_ok(seq, -LINUX_EBUSY));
        return;
    }
    let params = ClientStartParams {
        camera_index: req.camera_index,
        mode: req.mode,
        pixfmt: req.pixfmt,
        width: req.width,
        height: req.height,
        fps: req.fps,
        num_slots: req.num_slots,
    };
    match shared
        .start_client_stream(client_id, params, out_tx.clone())
        .await
    {
        Ok(stream) => {
            *active_stream = Some(stream);
            send_payload(out_tx, encode_resp_ok(seq, 0));
        }
        Err(status) => {
            send_payload(out_tx, encode_resp_ok(seq, status));
        }
    }
}

fn handle_register_slot<T: AhbTransport>(
    active_stream: Option<&ClientStream<T>>,
    out_tx: &mpsc::UnboundedSender<OutboundPacket>,
    msg: &[u8],
    seq: u32,
    mut fds: Vec<OwnedFd>,
) {
    let Ok((req, _)) = CamRegisterSlotReq::read_from_prefix(msg) else {
        send_payload(out_tx, encode_resp_ok(seq, -LINUX_EINVAL));
        return;
    };
    let Some(stream) = active_stream else {
        send_payload(out_tx, encode_resp_ok(seq, -LINUX_EINVAL));
        return;
    };
    if fds.len() != 1 {
        send_payload(out_tx, encode_resp_ok(seq, -LINUX_EINVAL));
        return;
    }
    let memfd = fds.pop().expect("verified len == 1");
    let status = stream.register_cpu_slot(req.slot_index, req.size, &memfd);
    send_payload(out_tx, encode_resp_ok(seq, status));
}

fn handle_lease_slot<T: AhbTransport>(
    shared: &ServerShared<T>,
    active_stream: Option<&ClientStream<T>>,
    out_tx: &mpsc::UnboundedSender<OutboundPacket>,
    msg: &[u8],
    seq: u32,
) {
    let Ok((req, _)) = CamLeaseSlotReq::read_from_prefix(msg) else {
        send_payload(out_tx, encode_resp_lease(seq, -LINUX_EINVAL, 0, 0, 0, 0, 0));
        return;
    };
    let Some(stream) = active_stream else {
        send_payload(out_tx, encode_resp_lease(seq, -LINUX_ENOENT, 0, 0, 0, 0, 0));
        return;
    };
    match shared.lease_client_slot(stream, req.slot_index, req.peer_id) {
        Ok(info) => send_payload(
            out_tx,
            encode_resp_lease(
                seq,
                0,
                info.pool_id,
                info.buf_id,
                info.generation,
                info.width,
                info.height,
            ),
        ),
        Err(status) => send_payload(out_tx, encode_resp_lease(seq, status, 0, 0, 0, 0, 0)),
    }
}

fn send_payload(out_tx: &mpsc::UnboundedSender<OutboundPacket>, payload: Vec<u8>) {
    let _ = out_tx.send(OutboundPacket {
        payload,
        fds: Vec::new(),
    });
}

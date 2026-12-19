//! Cross-process AHB import/export RPC handlers for `KmsServer`.

use std::os::fd::OwnedFd;
use std::sync::Arc;

use tokio::io::unix::AsyncFd;

use asl_media::async_seqpacket::send_packet_async;

use super::protocol::*;
use super::state::ServerState;

/// Handles `KMS_OP_{ATTACH_AHB_PRODUCER,IMPORT_EXTERNAL_AHB,RELEASE_EXTERNAL_AHB,
/// ATTACH_AHB_CONSUMER,EXPORT_COLOR_BUFFER_AHB}`. Returns `true` if `hdr.op` was handled.
pub(super) async fn handle_ahb_rpc(
    hdr: KmsHeader,
    payload: &[u8],
    fds: Vec<OwnedFd>,
    state: &mut ServerState,
    conn: &AsyncFd<OwnedFd>,
) -> bool {
    match hdr.op {
        KMS_OP_ATTACH_AHB_PRODUCER => {
            handle_attach_producer(hdr, fds, state, conn).await;
            true
        }
        KMS_OP_IMPORT_EXTERNAL_AHB => {
            handle_import_external_ahb(hdr, payload, fds, state, conn).await;
            true
        }
        KMS_OP_RELEASE_EXTERNAL_AHB => {
            handle_release_external_ahb(hdr, payload, state, conn).await;
            true
        }
        KMS_OP_ATTACH_AHB_CONSUMER => {
            handle_attach_consumer(hdr, fds, state, conn).await;
            true
        }
        KMS_OP_EXPORT_COLOR_BUFFER_AHB => {
            handle_export_color_buffer_ahb(hdr, payload, fds, state, conn).await;
            true
        }
        _ => false,
    }
}

async fn send_errno(conn: &AsyncFd<OwnedFd>, hdr: KmsHeader, errno: i32) {
    let _ = send_packet_async(
        conn,
        &encode_packet(hdr.op, hdr.req_id, errno as u32, &[]),
        &[],
    )
    .await;
}

async fn handle_attach_producer(
    hdr: KmsHeader,
    fds: Vec<OwnedFd>,
    state: &mut ServerState,
    conn: &AsyncFd<OwnedFd>,
) {
    let mut it = fds.into_iter();
    let (Some(ctrl_fd), Some(side_fd), None) = (it.next(), it.next(), it.next()) else {
        send_errno(conn, hdr, libc::EINVAL).await;
        return;
    };
    match state.backend.attach_ahb_producer(ctrl_fd, side_fd) {
        Ok(peer_channel_id) => {
            let body = encode_attach_ahb_producer_resp(peer_channel_id);
            let _ =
                send_packet_async(conn, &encode_packet(hdr.op, hdr.req_id, 0, &body), &[]).await;
        }
        Err(errno) => send_errno(conn, hdr, errno).await,
    }
}

async fn handle_import_external_ahb(
    hdr: KmsHeader,
    payload: &[u8],
    fds: Vec<OwnedFd>,
    state: &mut ServerState,
    conn: &AsyncFd<OwnedFd>,
) {
    let Some(req) = decode_import_external_ahb(payload) else {
        send_errno(conn, hdr, libc::EINVAL).await;
        return;
    };
    if fds.len() > 1 {
        send_errno(conn, hdr, libc::EINVAL).await;
        return;
    }
    let acquire_fence = fds.into_iter().next();
    let backend = Arc::clone(&state.backend);
    let res = tokio::task::spawn_blocking(move || backend.import_external_ahb(req, acquire_fence))
        .await
        .unwrap_or(Err(libc::EIO));
    match res {
        Ok(cb_handle) => {
            if req.existing_handle == 0 {
                state.imported_ext_handles.insert(cb_handle);
            }
            let body = encode_import_external_ahb_resp(cb_handle);
            let _ =
                send_packet_async(conn, &encode_packet(hdr.op, hdr.req_id, 0, &body), &[]).await;
        }
        Err(errno) => send_errno(conn, hdr, errno).await,
    }
}

async fn handle_release_external_ahb(
    hdr: KmsHeader,
    payload: &[u8],
    state: &mut ServerState,
    conn: &AsyncFd<OwnedFd>,
) {
    let Some(req) = decode_release_external_ahb(payload) else {
        send_errno(conn, hdr, libc::EINVAL).await;
        return;
    };
    state.imported_ext_handles.remove(&req.cb_handle);
    let backend = Arc::clone(&state.backend);
    let res = tokio::task::spawn_blocking(move || backend.release_external_ahb(req.cb_handle))
        .await
        .unwrap_or(Err(libc::EIO));
    match res {
        Ok(()) => send_errno(conn, hdr, 0).await,
        Err(errno) => send_errno(conn, hdr, errno).await,
    }
}

async fn handle_attach_consumer(
    hdr: KmsHeader,
    fds: Vec<OwnedFd>,
    state: &mut ServerState,
    conn: &AsyncFd<OwnedFd>,
) {
    let mut it = fds.into_iter();
    let (Some(ctrl_fd), Some(side_fd), None) = (it.next(), it.next(), it.next()) else {
        send_errno(conn, hdr, libc::EINVAL).await;
        return;
    };
    match state.backend.attach_ahb_consumer(ctrl_fd, side_fd) {
        Ok(peer_id) => {
            let body = encode_attach_ahb_consumer_resp(peer_id);
            let _ =
                send_packet_async(conn, &encode_packet(hdr.op, hdr.req_id, 0, &body), &[]).await;
        }
        Err(errno) => send_errno(conn, hdr, errno).await,
    }
}

async fn handle_export_color_buffer_ahb(
    hdr: KmsHeader,
    payload: &[u8],
    fds: Vec<OwnedFd>,
    state: &mut ServerState,
    conn: &AsyncFd<OwnedFd>,
) {
    let Some(req) = decode_export_color_buffer_ahb(payload) else {
        send_errno(conn, hdr, libc::EINVAL).await;
        return;
    };
    let acquire_fence = if req.has_acquire_fence != 0 {
        if fds.len() != 1 {
            send_errno(conn, hdr, libc::EINVAL).await;
            return;
        }
        fds.into_iter().next()
    } else {
        if !fds.is_empty() {
            send_errno(conn, hdr, libc::EINVAL).await;
            return;
        }
        None
    };
    let backend = Arc::clone(&state.backend);
    let res = tokio::task::spawn_blocking(move || {
        backend.export_color_buffer_ahb(req.cb_handle, req.peer_id, acquire_fence)
    })
    .await
    .unwrap_or(Err(libc::EIO));
    match res {
        Ok(exported) => {
            let body = encode_export_color_buffer_ahb_resp(exported);
            let _ =
                send_packet_async(conn, &encode_packet(hdr.op, hdr.req_id, 0, &body), &[]).await;
        }
        Err(errno) => send_errno(conn, hdr, errno).await,
    }
}

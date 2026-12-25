//! Cross-process AHB import/export RPC handlers for `KmsServer`.

use std::os::fd::OwnedFd;
use std::sync::Arc;

use tokio::io::unix::AsyncFd;
use tokio::sync::mpsc;

use asl_media::async_seqpacket::send_packet_async;

use crate::bridge::{ExportedColorBufferAhb, GraphicsBackend};

use super::protocol::*;
use super::state::ServerState;

pub(super) struct AsyncAhbReply {
    conn_gen: u64,
    hdr: KmsHeader,
    outcome: AsyncAhbOutcome,
}

enum AsyncAhbOutcome {
    ImportExternal {
        existing_handle: u32,
        result: Result<u32, i32>,
    },
    ReleaseExternal(Result<(), i32>),
    ExportColorBuffer(Result<ExportedColorBufferAhb, i32>),
}

/// Handles `KMS_OP_{ATTACH_AHB_PRODUCER,IMPORT_EXTERNAL_AHB,RELEASE_EXTERNAL_AHB,
/// ATTACH_AHB_CONSUMER,EXPORT_COLOR_BUFFER_AHB}`. Returns `true` if `hdr.op` was handled.
///
/// Blocking import/release/export calls are dispatched onto background tokio tasks so a slow
/// external AHB wait never stalls the KMS event loop (VSYNC, commits, or other RPCs).
pub(super) async fn handle_ahb_rpc(
    hdr: KmsHeader,
    payload: &[u8],
    fds: Vec<OwnedFd>,
    state: &mut ServerState,
    conn: &AsyncFd<OwnedFd>,
    conn_gen: u64,
    reply_tx: &mpsc::UnboundedSender<AsyncAhbReply>,
) -> bool {
    match hdr.op {
        KMS_OP_ATTACH_AHB_PRODUCER => {
            handle_attach_producer(hdr, fds, state, conn).await;
            true
        }
        KMS_OP_IMPORT_EXTERNAL_AHB => {
            handle_import_external_ahb(hdr, payload, fds, state, conn, conn_gen, reply_tx).await;
            true
        }
        KMS_OP_RELEASE_EXTERNAL_AHB => {
            handle_release_external_ahb(hdr, payload, state, conn, conn_gen, reply_tx).await;
            true
        }
        KMS_OP_ATTACH_AHB_CONSUMER => {
            handle_attach_consumer(hdr, fds, state, conn).await;
            true
        }
        KMS_OP_EXPORT_COLOR_BUFFER_AHB => {
            handle_export_color_buffer_ahb(hdr, payload, fds, state, conn, conn_gen, reply_tx)
                .await;
            true
        }
        _ => false,
    }
}

pub(super) async fn finish_async_ahb_reply(
    reply: AsyncAhbReply,
    current_conn_gen: u64,
    state: &mut ServerState,
    active_conn: Option<&AsyncFd<OwnedFd>>,
) {
    let stale_or_disconnected = reply.conn_gen != current_conn_gen || active_conn.is_none();
    if stale_or_disconnected {
        release_orphaned_import(&state.backend, &reply.outcome);
        return;
    }
    let conn = active_conn.expect("checked above");
    match reply.outcome {
        AsyncAhbOutcome::ImportExternal {
            existing_handle,
            result,
        } => match result {
            Ok(cb_handle) => {
                if existing_handle == 0 {
                    state.imported_ext_handles.insert(cb_handle);
                }
                let body = encode_import_external_ahb_resp(cb_handle);
                let _ = send_packet_async(
                    conn,
                    &encode_packet(reply.hdr.op, reply.hdr.req_id, 0, &body),
                    &[],
                )
                .await;
            }
            Err(errno) => send_errno(conn, reply.hdr, errno).await,
        },
        AsyncAhbOutcome::ReleaseExternal(res) => match res {
            Ok(()) => send_errno(conn, reply.hdr, 0).await,
            Err(errno) => send_errno(conn, reply.hdr, errno).await,
        },
        AsyncAhbOutcome::ExportColorBuffer(res) => match res {
            Ok(exported) => {
                let body = encode_export_color_buffer_ahb_resp(exported);
                let _ = send_packet_async(
                    conn,
                    &encode_packet(reply.hdr.op, reply.hdr.req_id, 0, &body),
                    &[],
                )
                .await;
            }
            Err(errno) => send_errno(conn, reply.hdr, errno).await,
        },
    }
}

fn release_orphaned_import(backend: &Arc<dyn GraphicsBackend>, outcome: &AsyncAhbOutcome) {
    if let AsyncAhbOutcome::ImportExternal {
        existing_handle: 0,
        result: Ok(cb_handle),
    } = *outcome
    {
        let backend = Arc::clone(backend);
        tokio::task::spawn_blocking(move || {
            let _ = backend.release_external_ahb(cb_handle);
        });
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
    conn_gen: u64,
    reply_tx: &mpsc::UnboundedSender<AsyncAhbReply>,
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
    let reply_tx = reply_tx.clone();
    tokio::spawn(async move {
        let backend_call = Arc::clone(&backend);
        let existing_handle = req.existing_handle;
        let res = tokio::task::spawn_blocking(move || {
            backend_call.import_external_ahb(req, acquire_fence)
        })
        .await
        .unwrap_or(Err(libc::EIO));
        let outcome = AsyncAhbOutcome::ImportExternal {
            existing_handle,
            result: res,
        };
        if let Err(err) = reply_tx.send(AsyncAhbReply {
            conn_gen,
            hdr,
            outcome,
        }) {
            release_orphaned_import(&backend, &err.0.outcome);
        }
    });
}

async fn handle_release_external_ahb(
    hdr: KmsHeader,
    payload: &[u8],
    state: &mut ServerState,
    conn: &AsyncFd<OwnedFd>,
    conn_gen: u64,
    reply_tx: &mpsc::UnboundedSender<AsyncAhbReply>,
) {
    let Some(req) = decode_release_external_ahb(payload) else {
        send_errno(conn, hdr, libc::EINVAL).await;
        return;
    };
    state.imported_ext_handles.remove(&req.cb_handle);
    let backend = Arc::clone(&state.backend);
    let reply_tx = reply_tx.clone();
    tokio::spawn(async move {
        let res = tokio::task::spawn_blocking(move || backend.release_external_ahb(req.cb_handle))
            .await
            .unwrap_or(Err(libc::EIO));
        let _ = reply_tx.send(AsyncAhbReply {
            conn_gen,
            hdr,
            outcome: AsyncAhbOutcome::ReleaseExternal(res),
        });
    });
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
    conn_gen: u64,
    reply_tx: &mpsc::UnboundedSender<AsyncAhbReply>,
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
    let reply_tx = reply_tx.clone();
    tokio::spawn(async move {
        let res = tokio::task::spawn_blocking(move || {
            backend.export_color_buffer_ahb(req.cb_handle, req.peer_id, acquire_fence)
        })
        .await
        .unwrap_or(Err(libc::EIO));
        let _ = reply_tx.send(AsyncAhbReply {
            conn_gen,
            hdr,
            outcome: AsyncAhbOutcome::ExportColorBuffer(res),
        });
    });
}

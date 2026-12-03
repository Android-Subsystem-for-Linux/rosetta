//! SEQPACKET Unix socket client speaking `rosetta.display` Protobuf to Android `DisplayRole`.

use crate::{
    proto::{
        self, ClientHello, ClipboardSet, ComposeLayer, GuestMessage, HostMessage, ImeCommit,
        ImeState, PointerLockRequest, PresentScene, ShmBufferCreate, ShmBufferDestroy,
        ShmBufferUpdate, guest_message, host_message,
    },
    sys::{
        ROSETTA_MAX_COMPOSE_LAYERS, ROSETTA_PROTOCOL_VERSION, WL_EVENT_ERROR, WL_EVENT_HANGUP,
        WL_EVENT_READABLE, sock_dir, wl_event_loop, wl_event_loop_add_fd, wl_event_loop_add_idle,
        wl_event_source, wl_event_source_remove,
    },
};
use prost::Message;
use std::{
    collections::VecDeque,
    ffi::{c_int, c_void},
    mem,
    os::fd::RawFd,
    ptr,
};

const MAX_CONTROL_PACKET: usize = 256 * 1024;
const MAX_DEFERRED_HOST_MSGS: usize = 32;

#[derive(Clone, Copy, Default)]
pub(crate) struct HostInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) refresh_mhz: u32,
    pub(crate) scale: f32,
    pub(crate) bgra_supported: bool,
}

pub(crate) type ConfigureCallback = fn(*mut c_void, u32, u32, u32, f32);

#[derive(Clone, Copy, Default)]
pub(crate) struct ControlCallbacks {
    pub(crate) on_frame_done: Option<fn(*mut c_void, u64, u64)>,
    pub(crate) on_configure: Option<ConfigureCallback>,
    pub(crate) on_visibility: Option<fn(*mut c_void, bool)>,
    pub(crate) on_clipboard: Option<fn(*mut c_void, &str, &[u8])>,
    pub(crate) on_ime_commit: Option<fn(*mut c_void, &ImeCommit)>,
}

pub(crate) struct ShmCreated {
    pub(crate) cb_handle: u32,
    pub(crate) memfd: RawFd,
    pub(crate) size: u64,
}

pub(crate) struct RosettaControl {
    fd: RawFd,
    event_loop: *mut wl_event_loop,
    fd_source: *mut wl_event_source,
    deferred_idle: *mut wl_event_source,
    cbs: ControlCallbacks,
    cb_data: *mut c_void,
    rx_buf: Vec<u8>,
    tx_buf: Vec<u8>,
    deferred: VecDeque<HostMessage>,
}

impl RosettaControl {
    /// Connects to `<sock_dir>/control`, completes `ClientHello`/`HostHello`, and registers the
    /// fd on `event_loop`.
    ///
    /// # Safety
    /// `event_loop` must be a valid `wl_event_loop` that outlives the returned control pointer.
    pub(crate) unsafe fn connect(event_loop: *mut wl_event_loop) -> Option<(*mut Self, HostInfo)> {
        let path = format!("{}/control", sock_dir());
        let fd = connect_seqpacket(&path)?;

        let mut ctrl = Box::new(Self {
            fd,
            event_loop,
            fd_source: ptr::null_mut(),
            deferred_idle: ptr::null_mut(),
            cbs: ControlCallbacks::default(),
            cb_data: ptr::null_mut(),
            rx_buf: vec![0u8; MAX_CONTROL_PACKET],
            tx_buf: Vec::with_capacity(16 * 1024),
            deferred: VecDeque::with_capacity(MAX_DEFERRED_HOST_MSGS),
        });

        let hello = GuestMessage {
            payload: Some(guest_message::Payload::Hello(ClientHello {
                protocol_version: ROSETTA_PROTOCOL_VERSION,
            })),
        };
        if !ctrl.send_guest_message(&hello) {
            return None;
        }

        let info = loop {
            let (reply, extra_fd) = ctrl.recv_host_message(true)?;
            close_if_valid(extra_fd);
            if let Some(host_message::Payload::Hello(h)) = reply.payload {
                break HostInfo {
                    width: if h.width != 0 { h.width } else { 1280 },
                    height: if h.height != 0 { h.height } else { 720 },
                    refresh_mhz: if h.refresh_mhz != 0 {
                        h.refresh_mhz
                    } else {
                        60_000
                    },
                    scale: if h.scale > 0.0 { h.scale } else { 1.0 },
                    bgra_supported: h.bgra_supported,
                };
            }
            ctrl.queue_deferred(reply);
        };

        let raw = Box::into_raw(ctrl);
        // SAFETY: `event_loop` is valid and `raw` remains pinned until `destroy` removes the source.
        let source = unsafe {
            wl_event_loop_add_fd(
                event_loop,
                (*raw).fd,
                WL_EVENT_READABLE,
                Some(on_control_readable),
                raw.cast(),
            )
        };
        if source.is_null() {
            // SAFETY: `raw` was just allocated by `Box::into_raw` and has no active sources.
            unsafe { Self::destroy(raw) };
            return None;
        }
        // SAFETY: `raw` is exclusively owned right after creation.
        unsafe {
            (*raw).fd_source = source;
        }
        Some((raw, info))
    }

    pub(crate) fn set_callbacks(&mut self, cbs: ControlCallbacks, data: *mut c_void) {
        self.cbs = cbs;
        self.cb_data = data;
        self.schedule_deferred_flush();
    }

    /// Destroys a control instance allocated by `connect`.
    ///
    /// # Safety
    /// `ptr` must be null or a valid pointer returned by `connect` and never used afterward.
    pub(crate) unsafe fn destroy(ptr: *mut Self) {
        if ptr.is_null() {
            return;
        }
        // SAFETY: caller transfers sole ownership of the boxed `RosettaControl`.
        let ctrl = unsafe { Box::from_raw(ptr) };
        drop(ctrl);
    }

    pub(crate) fn shm_create(
        &mut self,
        buffer_id: u32,
        width: u32,
        height: u32,
        drm_fourcc: u32,
        stride: u32,
        size: u64,
    ) -> Option<ShmCreated> {
        let req = GuestMessage {
            payload: Some(guest_message::Payload::ShmCreate(ShmBufferCreate {
                buffer_id,
                width,
                height,
                drm_fourcc,
                stride,
                size,
            })),
        };
        if !self.send_guest_message(&req) {
            return None;
        }

        loop {
            let (reply, fd) = self.recv_host_message(true)?;
            if let Some(host_message::Payload::ShmCreated(created)) = &reply.payload
                && created.buffer_id == buffer_id
            {
                if created.ok && fd >= 0 && created.cb_handle != 0 {
                    return Some(ShmCreated {
                        cb_handle: created.cb_handle,
                        memfd: fd,
                        size: created.size,
                    });
                }
                close_if_valid(fd);
                return None;
            }
            close_if_valid(fd);
            self.queue_deferred(reply);
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "mirrors proto ShmBufferUpdate fields directly"
    )]
    pub(crate) fn shm_update(
        &mut self,
        buffer_id: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        offset: u32,
        stride: u32,
        drm_fourcc: u32,
    ) -> bool {
        let req = GuestMessage {
            payload: Some(guest_message::Payload::ShmUpdate(ShmBufferUpdate {
                buffer_id,
                x,
                y,
                width,
                height,
                offset,
                stride,
                drm_fourcc,
            })),
        };
        self.send_guest_message(&req)
    }

    pub(crate) fn shm_destroy(&mut self, buffer_id: u32) {
        let req = GuestMessage {
            payload: Some(guest_message::Payload::ShmDestroy(ShmBufferDestroy {
                buffer_id,
            })),
        };
        let _ = self.send_guest_message(&req);
    }

    pub(crate) fn present_scene(&mut self, frame_seq: u64, layers: &[ComposeLayer]) -> bool {
        let count = layers.len().min(ROSETTA_MAX_COMPOSE_LAYERS);
        let req = GuestMessage {
            payload: Some(guest_message::Payload::Present(PresentScene {
                frame_seq,
                layers: layers[..count].to_vec(),
            })),
        };
        self.send_guest_message(&req)
    }

    pub(crate) fn send_clipboard(&mut self, mime_type: &str, bytes: &[u8]) -> bool {
        let req = GuestMessage {
            payload: Some(guest_message::Payload::ClipboardSet(ClipboardSet {
                mime_type: mime_type.to_owned(),
                data: bytes.to_vec(),
            })),
        };
        self.send_guest_message(&req)
    }

    pub(crate) fn send_pointer_lock(&mut self, locked: bool) -> bool {
        let req = GuestMessage {
            payload: Some(guest_message::Payload::PointerLock(PointerLockRequest {
                locked,
            })),
        };
        self.send_guest_message(&req)
    }

    pub(crate) fn send_ime_state(
        &mut self,
        active: bool,
        cursor_x: i32,
        cursor_y: i32,
        cursor_width: i32,
        cursor_height: i32,
    ) -> bool {
        let req = GuestMessage {
            payload: Some(guest_message::Payload::ImeState(ImeState {
                active,
                cursor_x,
                cursor_y,
                cursor_width,
                cursor_height,
            })),
        };
        self.send_guest_message(&req)
    }

    fn send_guest_message(&mut self, msg: &GuestMessage) -> bool {
        if self.fd < 0 {
            return false;
        }
        let encoded_len = msg.encoded_len();
        if encoded_len == 0 || encoded_len > MAX_CONTROL_PACKET {
            return false;
        }
        self.tx_buf.clear();
        if msg.encode(&mut self.tx_buf).is_err() {
            return false;
        }
        loop {
            // SAFETY: `self.fd` is an open SEQPACKET socket and `tx_buf` is valid for its length.
            let n = unsafe {
                libc::send(
                    self.fd,
                    self.tx_buf.as_ptr().cast(),
                    self.tx_buf.len(),
                    libc::MSG_NOSIGNAL,
                )
            };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                eprintln!("wlroots-rosetta: control send failed: {err}");
                return false;
            }
            return n as usize == self.tx_buf.len();
        }
    }

    fn recv_host_message(&mut self, blocking: bool) -> Option<(HostMessage, RawFd)> {
        if self.fd < 0 {
            return None;
        }
        #[repr(C)]
        union CmsgBuf {
            _align: libc::cmsghdr,
            buf: [u8; 64],
        }
        let mut cmsg_buf = CmsgBuf { buf: [0u8; 64] };
        // SAFETY: `CMSG_SPACE(sizeof(RawFd))` is at most 32 bytes on aarch64/x86_64 Linux.
        let cmsg_space = unsafe { libc::CMSG_SPACE(mem::size_of::<RawFd>() as u32) as usize };
        debug_assert!(cmsg_space <= 64);

        let mut iov = libc::iovec {
            iov_base: self.rx_buf.as_mut_ptr().cast(),
            iov_len: self.rx_buf.len(),
        };
        // SAFETY: `msghdr` is zero-initialized before populating all required fields.
        let mut hdr: libc::msghdr = unsafe { mem::zeroed() };
        hdr.msg_iov = &raw mut iov;
        hdr.msg_iovlen = 1;
        // SAFETY: accessing the byte buffer member of `CmsgBuf`.
        hdr.msg_control = unsafe { cmsg_buf.buf.as_mut_ptr().cast() };
        hdr.msg_controllen = cmsg_space as _;

        let flags = libc::MSG_CMSG_CLOEXEC | if blocking { 0 } else { libc::MSG_DONTWAIT };
        let n = loop {
            // SAFETY: `hdr` points to valid `rx_buf` and aligned `cmsg_buf`.
            let rc = unsafe { libc::recvmsg(self.fd, &raw mut hdr, flags) };
            if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break rc;
        };
        if n <= 0 {
            return None;
        }

        let mut received_fd: RawFd = -1;
        // SAFETY: iterating valid control messages populated by `recvmsg`.
        unsafe {
            let mut c = libc::CMSG_FIRSTHDR(&raw const hdr);
            while !c.is_null() {
                if (*c).cmsg_level == libc::SOL_SOCKET
                    && (*c).cmsg_type == libc::SCM_RIGHTS
                    && (*c).cmsg_len as usize
                        >= libc::CMSG_LEN(mem::size_of::<RawFd>() as u32) as usize
                {
                    ptr::copy_nonoverlapping(
                        libc::CMSG_DATA(c),
                        (&raw mut received_fd).cast::<u8>(),
                        mem::size_of::<RawFd>(),
                    );
                    break;
                }
                c = libc::CMSG_NXTHDR(&raw const hdr, c);
            }
        }

        match HostMessage::decode(&self.rx_buf[..n as usize]) {
            Ok(msg) => Some((msg, received_fd)),
            Err(_) => {
                close_if_valid(received_fd);
                None
            }
        }
    }

    fn dispatch(&self, msg: &HostMessage) {
        let Some(payload) = &msg.payload else {
            return;
        };
        match payload {
            host_message::Payload::FrameDone(fd) => {
                if let Some(cb) = self.cbs.on_frame_done {
                    cb(self.cb_data, fd.frame_seq, fd.vsync_time_ns);
                }
            }
            host_message::Payload::Configure(cfg) => {
                if let Some(cb) = self.cbs.on_configure {
                    cb(
                        self.cb_data,
                        cfg.width,
                        cfg.height,
                        cfg.refresh_mhz,
                        cfg.scale,
                    );
                }
            }
            host_message::Payload::Visibility(vis) => {
                if let Some(cb) = self.cbs.on_visibility {
                    cb(self.cb_data, vis.visible);
                }
            }
            host_message::Payload::ClipboardSet(clip) => {
                if let Some(cb) = self.cbs.on_clipboard {
                    cb(self.cb_data, &clip.mime_type, &clip.data);
                }
            }
            host_message::Payload::ImeCommit(commit) => {
                if let Some(cb) = self.cbs.on_ime_commit {
                    cb(self.cb_data, commit);
                }
            }
            host_message::Payload::Hello(_) | host_message::Payload::ShmCreated(_) => {}
        }
    }

    fn queue_deferred(&mut self, msg: HostMessage) {
        if self.deferred.len() >= MAX_DEFERRED_HOST_MSGS {
            eprintln!("wlroots-rosetta: deferred control queue full, dropping event");
            return;
        }
        self.deferred.push_back(msg);
        self.schedule_deferred_flush();
    }

    fn schedule_deferred_flush(&mut self) {
        if !self.deferred.is_empty() && self.deferred_idle.is_null() && !self.event_loop.is_null() {
            let raw: *mut Self = self;
            // SAFETY: `self` is heap-pinned by `Box::into_raw` and `Drop` removes `deferred_idle`.
            self.deferred_idle = unsafe {
                wl_event_loop_add_idle(self.event_loop, Some(flush_deferred_idle), raw.cast())
            };
        }
    }
}

impl Drop for RosettaControl {
    fn drop(&mut self) {
        if !self.deferred_idle.is_null() {
            // SAFETY: `deferred_idle` is an active idle source owned by this instance.
            unsafe {
                wl_event_source_remove(self.deferred_idle);
            }
        }
        if !self.fd_source.is_null() {
            // SAFETY: `fd_source` is an active fd source owned by this instance.
            unsafe {
                wl_event_source_remove(self.fd_source);
            }
        }
        close_if_valid(self.fd);
    }
}

unsafe extern "C" fn flush_deferred_idle(data: *mut c_void) {
    // SAFETY: `data` is the pinned `RosettaControl` pointer registered in `schedule_deferred_flush`.
    let ctrl = unsafe { &mut *data.cast::<RosettaControl>() };
    ctrl.deferred_idle = ptr::null_mut();
    let batch: Vec<_> = ctrl.deferred.drain(..).collect();
    for msg in &batch {
        ctrl.dispatch(msg);
    }
}

unsafe extern "C" fn on_control_readable(_fd: c_int, mask: u32, data: *mut c_void) -> c_int {
    // SAFETY: `data` is the pinned `RosettaControl` pointer registered in `connect`.
    let ctrl = unsafe { &mut *data.cast::<RosettaControl>() };
    if (mask & (WL_EVENT_HANGUP | WL_EVENT_ERROR)) != 0 {
        eprintln!("wlroots-rosetta: host control socket closed");
        if !ctrl.fd_source.is_null() {
            // SAFETY: removing our own event source on hangup/error.
            unsafe {
                wl_event_source_remove(ctrl.fd_source);
            }
            ctrl.fd_source = ptr::null_mut();
        }
        close_if_valid(ctrl.fd);
        ctrl.fd = -1;
        return 0;
    }

    while let Some((msg, extra_fd)) = ctrl.recv_host_message(false) {
        close_if_valid(extra_fd);
        ctrl.dispatch(&msg);
    }
    0
}

fn connect_seqpacket(path: &str) -> Option<RawFd> {
    // SAFETY: `sun_path` size is fixed in `libc::sockaddr_un`.
    let mut addr: libc::sockaddr_un = unsafe { mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes.len() >= addr.sun_path.len() {
        eprintln!("wlroots-rosetta: control socket path too long: {path}");
        return None;
    }
    // SAFETY: copying `bytes` into zeroed `sun_path` with NUL terminator preserved.
    unsafe {
        ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            addr.sun_path.as_mut_ptr().cast::<u8>(),
            bytes.len(),
        );
    }

    // SAFETY: standard Unix SEQPACKET socket creation and connect.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return None;
    }
    // SAFETY: `addr` is properly initialized for `AF_UNIX`.
    let rc = unsafe {
        libc::connect(
            fd,
            (&raw const addr).cast::<libc::sockaddr>(),
            mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        eprintln!("wlroots-rosetta: connect({path}) failed: {err}");
        close_if_valid(fd);
        return None;
    }
    Some(fd)
}

pub(crate) fn close_if_valid(fd: RawFd) {
    if fd >= 0 {
        // SAFETY: `fd` is an owned valid descriptor.
        unsafe {
            libc::close(fd);
        }
    }
}

pub(crate) fn compose_mode(mode: proto::ComposeMode) -> i32 {
    mode as i32
}

pub(crate) fn blend_mode(mode: proto::BlendMode) -> i32 {
    mode as i32
}

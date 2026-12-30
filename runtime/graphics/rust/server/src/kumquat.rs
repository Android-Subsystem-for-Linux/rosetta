//! Embedded Kumquat GPU server lifecycle, accept loop, and per-client worker concurrency.

use std::collections::HashMap;
use std::os::fd::BorrowedFd;
use std::sync::{Condvar, Mutex};

use rustix::net::{Shutdown, shutdown};

use crate::util::{CondvarUnpoisonExt, MutexUnpoisonExt};

/// Maximum concurrent client connections accepted by `KumquatServer` before rejecting new peers.
#[cfg_attr(
    not(all(target_os = "android", feature = "android-graphics")),
    allow(dead_code)
)]
pub(crate) const MAX_ACTIVE_CLIENTS: usize = 128;

struct ActiveClients {
    shutting_down: bool,
    fds: HashMap<u64, i32>,
}

#[cfg_attr(
    not(all(target_os = "android", feature = "android-graphics")),
    allow(dead_code)
)]
struct ClientTracker {
    max_clients: usize,
    state: Mutex<ActiveClients>,
    drained: Condvar,
}

#[cfg_attr(
    not(all(target_os = "android", feature = "android-graphics")),
    allow(dead_code)
)]
impl ClientTracker {
    fn new() -> Self {
        Self::with_max_clients(MAX_ACTIVE_CLIENTS)
    }

    fn with_max_clients(max_clients: usize) -> Self {
        Self {
            max_clients,
            state: Mutex::new(ActiveClients {
                shutting_down: false,
                fds: HashMap::new(),
            }),
            drained: Condvar::new(),
        }
    }

    fn register(&self, conn_id: u64, raw_fd: i32) -> Result<(), String> {
        let mut st = self.state.lock_unpoison();
        if st.shutting_down {
            return Err(format!(
                "kumquat rejecting client {conn_id}: server is shutting down"
            ));
        }
        if st.fds.len() >= self.max_clients {
            return Err(format!(
                "kumquat rejecting client {conn_id}: active client limit reached ({}/{})",
                st.fds.len(),
                self.max_clients
            ));
        }
        st.fds.insert(conn_id, raw_fd);
        Ok(())
    }

    fn remove_unspawned(&self, conn_id: u64) {
        let mut st = self.state.lock_unpoison();
        st.fds.remove(&conn_id);
        if st.fds.is_empty() {
            self.drained.notify_all();
        }
    }

    fn unregister_and_close<T>(&self, conn_id: u64, client: T) {
        let mut st = self.state.lock_unpoison();
        st.fds.remove(&conn_id);
        drop(client);
        if st.fds.is_empty() {
            self.drained.notify_all();
        }
    }

    fn is_shutting_down(&self) -> bool {
        self.state.lock_unpoison().shutting_down
    }

    fn shutdown_and_wait(&self, on_shutdown: impl FnOnce()) {
        {
            let mut st = self.state.lock_unpoison();
            st.shutting_down = true;
            for &fd in st.fds.values() {
                // SAFETY: `fd` belongs to a live client connection that cannot drop its socket
                // until it acquires `self.state` and removes itself from `st.fds`.
                let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
                let _ = shutdown(borrowed, Shutdown::Both);
            }
        }
        on_shutdown();
        let mut st = self.state.lock_unpoison();
        while !st.fds.is_empty() {
            st = self.drained.wait_unpoison(st);
        }
    }
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
mod server {
    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::c_void;
    use std::os::fd::{AsFd, AsRawFd};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, mpsc};
    use std::thread::{self, JoinHandle};

    use log::{debug, error, info, warn};
    use magma_gpu::util::{
        AsBorrowedDescriptor, EventSignaler, EventWaiter, Listener, MemoryMapping, WaitContext,
        WaitTimeout, create_event_pair,
    };

    use super::ClientTracker;
    use crate::bridge::{self, GpuDeviceInfo};
    use crate::kumquat_client::ClientConnection;
    use crate::pixel::VulkanExternalMemoryMode;
    use crate::probe::VulkanDeviceInfo;
    use crate::stream_renderer::{GfxstreamRenderer, StreamFence};
    use crate::syncobj_registry::SyncobjRegistry;
    use crate::util::MutexUnpoisonExt;

    const CONN_ID_SHUTDOWN: u64 = 0;
    const CONN_ID_LISTENER: u64 = 1;
    // Keep Kumquat resource handles disjoint from FrameBuffer::genHandleLocked() (1, 2, ...)
    // and Native2dStore (0x8000_0000..).
    const KUMQUAT_ID_BASE: u32 = 0x4000_0000;
    const KUMQUAT_ID_LIMIT: u32 = 0x8000_0000;

    pub(crate) struct TrackedResource {
        pub(crate) attached_contexts: BTreeSet<u32>,
        pub(crate) mapping: Option<Arc<MemoryMapping>>,
    }

    struct FenceTable {
        pending: Mutex<BTreeMap<u64, EventSignaler>>,
    }

    /// Serializes Kumquat's resource/context tracking alongside non-transfer `VirtioGpuFrontend`
    /// operations. Pipe transfers, resource unrefs, and context teardown run outside this lock and
    /// synchronize inside `libgfxstream_backend.so` (`mStateMutex` and per-resource `IovState::mutex`).
    pub(crate) struct RendererState {
        pub(crate) renderer: GfxstreamRenderer,
        pub(crate) resources: BTreeMap<u32, TrackedResource>,
        pub(crate) active_contexts: BTreeSet<u32>,
    }

    pub type RenderThreadsChangedFn = Arc<dyn Fn() + Send + Sync>;
    pub type ResourceUnrefFn = Arc<dyn Fn(u32) + Send + Sync>;

    pub(crate) struct GpuState {
        renderer_state: Mutex<RendererState>,
        pub(crate) syncobjs: Arc<SyncobjRegistry>,
        pub(crate) host_caps: u32,
        fences: Arc<FenceTable>,
        next_id: AtomicU32,
        on_render_threads_changed: Option<RenderThreadsChangedFn>,
        on_resource_unref: Option<ResourceUnrefFn>,
    }

    pub struct KumquatServer {
        socket_path: PathBuf,
        shutdown_event: EventSignaler,
        thread: Option<JoinHandle<()>>,
        gpu_info: GpuDeviceInfo,
    }

    impl KumquatServer {
        pub fn start(
            socket_path: PathBuf,
            syncobjs: Arc<SyncobjRegistry>,
            vulkan: Option<VulkanDeviceInfo>,
            on_render_threads_changed: Option<RenderThreadsChangedFn>,
            on_resource_unref: Option<ResourceUnrefFn>,
        ) -> Result<Self, String> {
            let (shutdown_event, loop_shutdown) =
                create_event_pair().map_err(|e| format!("create kumquat shutdown eventfd: {e}"))?;

            let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<GpuDeviceInfo, String>>(1);
            let thread_path = socket_path.clone();

            let thread = thread::Builder::new()
                .name("asl-kumquat".into())
                .spawn(move || {
                    match init_kumquat(
                        &thread_path,
                        loop_shutdown,
                        syncobjs,
                        vulkan.as_ref(),
                        on_render_threads_changed,
                        on_resource_unref,
                    ) {
                        Ok((mut runner, info)) => {
                            let _ = ready_tx.send(Ok(info));
                            runner.serve();
                        }
                        Err(err) => {
                            let _ = ready_tx.send(Err(err));
                        }
                    }
                })
                .map_err(|e| format!("spawn kumquat thread: {e}"))?;

            let gpu_info = ready_rx.recv().map_err(|_| {
                "kumquat thread exited before reporting initialization".to_string()
            })??;

            Ok(Self {
                socket_path,
                shutdown_event,
                thread: Some(thread),
                gpu_info,
            })
        }

        pub fn gpu_info(&self) -> &GpuDeviceInfo {
            &self.gpu_info
        }

        pub fn stop(&mut self) {
            let _ = self.shutdown_event.signal();
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }

    impl Drop for KumquatServer {
        fn drop(&mut self) {
            self.stop();
        }
    }

    struct KumquatRunner {
        wait_ctx: WaitContext,
        listener: Listener,
        _shutdown_event: EventWaiter,
        gpu: Arc<GpuState>,
        tracker: Arc<ClientTracker>,
        next_conn_id: u64,
    }

    fn init_kumquat(
        socket_path: &PathBuf,
        shutdown_event: EventWaiter,
        syncobjs: Arc<SyncobjRegistry>,
        vulkan: Option<&VulkanDeviceInfo>,
        on_render_threads_changed: Option<RenderThreadsChangedFn>,
        on_resource_unref: Option<ResourceUnrefFn>,
    ) -> Result<(KumquatRunner, GpuDeviceInfo), String> {
        // Select the hardware EGL/GLES driver inside libgfxstream_backend.so (upstream defaults
        // to SwiftShader when ANDROID_EMU_RENDERER is unset) and disable desktop GL Core Profile
        // via upstream's ANDROID_EGL_ON_EGL switch so native Android GLES drivers use ESSL shaders.
        // When a real hardware Vulkan GPU was probed, pin its physical device index explicitly so
        // gfxstream's version-weighted heuristic cannot prefer a software Vulkan ICD.
        bridge::set_gfxstream_env("ANDROID_EMU_RENDERER", "host");
        bridge::set_gfxstream_env("ANDROID_EGL_ON_EGL", "1");
        if let Some(vk) = vulkan {
            bridge::set_gfxstream_env("ANDROID_EMU_VK_SELECT_GPU", &vk.device_index.to_string());
        } else {
            bridge::set_gfxstream_env("ANDROID_EMU_VK_SELECT_GPU", "");
        }

        let _ = std::fs::remove_file(socket_path);
        let vulkan_external_memory_mode = vulkan.map(|v| v.external_memory_mode);
        let zink_capable = vulkan.is_some_and(|v| v.zink_capable);
        let gpu = Arc::new(GpuState::new(
            syncobjs,
            vulkan_external_memory_mode,
            zink_capable,
            on_render_threads_changed,
            on_resource_unref,
        )?);
        let info = bridge::device_info().unwrap_or(GpuDeviceInfo {
            vendor: String::new(),
            renderer: String::new(),
            version: String::new(),
        });
        info!(
            "gfxstream host initialized: vendor='{}' renderer='{}' version='{}'",
            info.vendor, info.renderer, info.version
        );

        let listener = Listener::bind(socket_path)
            .map_err(|e| format!("kumquat bind({}): {e}", socket_path.display()))?;
        let wait_ctx = WaitContext::new().map_err(|e| format!("kumquat WaitContext::new: {e}"))?;
        wait_ctx
            .add(CONN_ID_SHUTDOWN, shutdown_event.as_borrowed_descriptor())
            .map_err(|e| format!("kumquat register shutdown fd: {e}"))?;
        wait_ctx
            .add(CONN_ID_LISTENER, listener.as_borrowed_descriptor())
            .map_err(|e| format!("kumquat register listener fd: {e}"))?;

        Ok((
            KumquatRunner {
                wait_ctx,
                listener,
                _shutdown_event: shutdown_event,
                gpu,
                tracker: Arc::new(ClientTracker::new()),
                next_conn_id: CONN_ID_LISTENER + 1,
            },
            info,
        ))
    }

    impl KumquatRunner {
        fn serve(&mut self) {
            loop {
                let events = match self.wait_ctx.wait(WaitTimeout::NoTimeout) {
                    Ok(ev) => ev,
                    Err(err) => {
                        error!("kumquat wait failed: {err}");
                        break;
                    }
                };
                for event in events {
                    if event.connection_id == CONN_ID_SHUTDOWN {
                        self.tracker
                            .shutdown_and_wait(|| self.gpu.close_all_contexts());
                        return;
                    }
                    if event.connection_id == CONN_ID_LISTENER {
                        self.accept_client();
                    }
                }
            }
            self.tracker
                .shutdown_and_wait(|| self.gpu.close_all_contexts());
        }

        fn accept_client(&mut self) {
            match self.listener.accept() {
                Ok(tube) => {
                    let conn_id = self.next_conn_id;
                    self.next_conn_id += 1;
                    let client = ClientConnection::new(tube);
                    let raw_fd = client.as_borrowed_descriptor().as_fd().as_raw_fd();
                    if let Err(err) = self.tracker.register(conn_id, raw_fd) {
                        warn!("{err}");
                        return;
                    }
                    let gpu = Arc::clone(&self.gpu);
                    let tracker = Arc::clone(&self.tracker);
                    let spawn_res = thread::Builder::new()
                        .name(format!("asl-kq-{conn_id}"))
                        .spawn(move || run_client_loop(conn_id, client, gpu, &tracker));
                    if let Err(err) = spawn_res {
                        warn!("kumquat spawn client {conn_id} thread failed: {err}");
                        self.tracker.remove_unspawned(conn_id);
                    }
                }
                Err(err) => warn!("kumquat accept failed: {err}"),
            }
        }
    }

    fn run_client_loop(
        conn_id: u64,
        mut client: ClientConnection,
        gpu: Arc<GpuState>,
        tracker: &Arc<ClientTracker>,
    ) {
        gpu.notify_render_threads_changed();
        let on_exit = gpu.on_render_threads_changed_clone();
        let mut read_buf = [0u8; crate::kumquat_client::MAX_COMMAND_SIZE];
        let mut cmd_buf = [0u8; crate::kumquat_client::MAX_COMMAND_SIZE];
        loop {
            match client.process_messages(&gpu, &mut read_buf, &mut cmd_buf) {
                Ok(true) => break,
                Ok(false) => {}
                Err(err) => {
                    if !tracker.is_shutting_down() {
                        warn!("kumquat client {conn_id} protocol error: {err}");
                    }
                    break;
                }
            }
        }
        gpu.cleanup_contexts(&client.contexts);
        // Drop `Arc<GpuState>` before signaling `tracker` so `stream_renderer_teardown()`
        // always runs on the original `asl-kumquat` thread after all workers drain.
        drop(gpu);
        tracker.unregister_and_close(conn_id, client);
        if !tracker.is_shutting_down()
            && let Some(cb) = on_exit
        {
            cb();
        }
    }

    unsafe extern "C" fn on_gfxstream_fence(user_data: *mut c_void, fence_data: *mut StreamFence) {
        if user_data.is_null() || fence_data.is_null() {
            return;
        }
        // SAFETY: `user_data` is a leaked `Arc<FenceTable>` kept alive until after `stream_renderer_teardown`.
        let table = unsafe { &*(user_data as *const FenceTable) };
        // SAFETY: `fence_data` is a valid pointer provided by gfxstream's fence callback.
        let fence_id = unsafe { (*fence_data).fence_id };
        if let Some(signaler) = table.pending.lock_unpoison().remove(&fence_id) {
            let _ = signaler.signal();
        }
    }

    fn drop_fence_cookie(ptr: *mut c_void) {
        if !ptr.is_null() {
            // SAFETY: Reconstructs the `Arc<FenceTable>` created via `Arc::into_raw` in `GpuState::new`.
            unsafe { drop(Arc::from_raw(ptr as *const FenceTable)) };
        }
    }

    impl GpuState {
        fn new(
            syncobjs: Arc<SyncobjRegistry>,
            vulkan_external_memory_mode: Option<VulkanExternalMemoryMode>,
            zink_capable: bool,
            on_render_threads_changed: Option<RenderThreadsChangedFn>,
            on_resource_unref: Option<ResourceUnrefFn>,
        ) -> Result<Self, String> {
            let fences = Arc::new(FenceTable {
                pending: Mutex::new(BTreeMap::new()),
            });
            let cookie = Arc::into_raw(Arc::clone(&fences)) as *mut c_void;
            let renderer = GfxstreamRenderer::init(
                cookie,
                on_gfxstream_fence,
                drop_fence_cookie,
                vulkan_external_memory_mode,
            )?;
            let mut host_caps = crate::kumquat_sync::HOST_CAP_GLES;
            if vulkan_external_memory_mode.is_some() {
                host_caps |= crate::kumquat_sync::HOST_CAP_VULKAN;
            }
            if zink_capable {
                host_caps |= crate::kumquat_sync::HOST_CAP_ZINK;
            }
            Ok(Self {
                renderer_state: Mutex::new(RendererState {
                    renderer,
                    resources: BTreeMap::new(),
                    active_contexts: BTreeSet::new(),
                }),
                syncobjs,
                host_caps,
                fences,
                next_id: AtomicU32::new(KUMQUAT_ID_BASE),
                on_render_threads_changed,
                on_resource_unref,
            })
        }

        fn notify_resource_unref(&self, res_id: u32) {
            if let Some(cb) = &self.on_resource_unref {
                cb(res_id);
            }
        }

        pub(crate) fn notify_render_threads_changed(&self) {
            if let Some(cb) = &self.on_render_threads_changed {
                cb();
            }
        }

        fn on_render_threads_changed_clone(&self) -> Option<RenderThreadsChangedFn> {
            self.on_render_threads_changed.as_ref().map(Arc::clone)
        }

        pub(crate) fn lock_renderer(&self) -> MutexGuard<'_, RendererState> {
            self.renderer_state.lock_unpoison()
        }

        pub(crate) fn allocate_id(&self) -> u32 {
            loop {
                let cur = self.next_id.load(Ordering::Relaxed);
                let next = cur
                    .checked_add(1)
                    .filter(|&v| (KUMQUAT_ID_BASE..KUMQUAT_ID_LIMIT).contains(&v))
                    .unwrap_or(KUMQUAT_ID_BASE);
                if self
                    .next_id
                    .compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                {
                    return cur;
                }
            }
        }

        pub(crate) fn insert_pending_fence(&self, fence_id: u64, signaler: EventSignaler) {
            self.fences
                .pending
                .lock_unpoison()
                .insert(fence_id, signaler);
        }

        pub(crate) fn remove_pending_fence(&self, fence_id: u64) {
            self.fences.pending.lock_unpoison().remove(&fence_id);
        }

        pub(crate) fn detach_and_maybe_unref(&self, ctx_id: u32, resource_id: u32) {
            let to_unref = {
                let mut st = self.lock_renderer();
                detach_resource_locked(&mut st, ctx_id, resource_id)
            };
            if let Some((res_id, _mapping)) = to_unref {
                GfxstreamRenderer::unref_resource(res_id);
                self.notify_resource_unref(res_id);
            }
        }

        fn close_all_contexts(&self) {
            let to_destroy: Vec<u32> = {
                let mut st = self.lock_renderer();
                std::mem::take(&mut st.active_contexts)
                    .into_iter()
                    .collect()
            };
            let destroyed_any = !to_destroy.is_empty();
            for ctx_id in to_destroy {
                GfxstreamRenderer::destroy_context(ctx_id);
            }
            if destroyed_any {
                self.notify_render_threads_changed();
            }
        }

        pub(crate) fn cleanup_contexts(&self, contexts: &BTreeSet<u32>) {
            if contexts.is_empty() {
                return;
            }
            let mut to_unref = Vec::new();
            let mut to_destroy = Vec::new();
            {
                let mut st = self.lock_renderer();
                for &ctx_id in contexts {
                    if st.active_contexts.remove(&ctx_id) {
                        to_destroy.push(ctx_id);
                    }
                    let attached_ids: Vec<u32> = st
                        .resources
                        .iter()
                        .filter_map(|(&res_id, res)| {
                            res.attached_contexts.contains(&ctx_id).then_some(res_id)
                        })
                        .collect();
                    for res_id in attached_ids {
                        if let Some(entry) = detach_resource_locked(&mut st, ctx_id, res_id) {
                            to_unref.push(entry);
                        }
                    }
                }
            }
            // Unref resources and destroy contexts outside `renderer_state` so closing pipes
            // and joining RenderThreads never blocks unrelated clients. Keep `Arc<MemoryMapping>`
            // alive until after `unref_resource` completes.
            for (res_id, _mapping) in to_unref {
                GfxstreamRenderer::unref_resource(res_id);
                self.notify_resource_unref(res_id);
            }
            let destroyed_any = !to_destroy.is_empty();
            for ctx_id in to_destroy {
                GfxstreamRenderer::destroy_context(ctx_id);
            }
            if destroyed_any {
                self.notify_render_threads_changed();
            }
        }
    }

    fn detach_resource_locked(
        st: &mut RendererState,
        ctx_id: u32,
        resource_id: u32,
    ) -> Option<(u32, Option<Arc<MemoryMapping>>)> {
        let Some(mut res) = st.resources.remove(&resource_id) else {
            // A short-lived producer may exit and unref a resource before a consumer
            // detaches its imported dmabuf handle; ignore stale detaches so the
            // consumer's kumquat connection remains healthy.
            debug!(
                "ignoring detach of already-released kumquat resource {resource_id} from ctx {ctx_id}"
            );
            return None;
        };
        GfxstreamRenderer::ctx_detach_resource(ctx_id, resource_id);
        res.attached_contexts.remove(&ctx_id);
        if res.attached_contexts.is_empty() {
            if res.mapping.is_some() {
                GfxstreamRenderer::detach_backing(resource_id);
            }
            Some((resource_id, res.mapping))
        } else {
            st.resources.insert(resource_id, res);
            None
        }
    }
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub(crate) use server::{GpuState, KumquatServer, TrackedResource};

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;
    use std::sync::Arc;
    use std::thread;

    use asl_media::seqpacket::create_stream_pair;

    use super::{ClientTracker, MAX_ACTIVE_CLIENTS};

    #[test]
    fn client_tracker_enforces_max_active_clients_limit_and_reclaims_slots() {
        let tracker = ClientTracker::new();
        for id in 0..(MAX_ACTIVE_CLIENTS as u64) {
            tracker.register(id, 1000 + id as i32).expect("within cap");
        }
        let err = tracker
            .register(MAX_ACTIVE_CLIENTS as u64, 9999)
            .expect_err("129th concurrent client must be rejected");
        assert!(err.contains(&MAX_ACTIVE_CLIENTS.to_string()), "got: {err}");

        tracker.remove_unspawned(0);
        tracker
            .register(MAX_ACTIVE_CLIENTS as u64, 9999)
            .expect("slot freed via remove_unspawned");
        assert!(
            tracker
                .register(MAX_ACTIVE_CLIENTS as u64 + 1, 10000)
                .is_err()
        );

        tracker.unregister_and_close(1, ());
        tracker
            .register(MAX_ACTIVE_CLIENTS as u64 + 1, 10000)
            .expect("slot freed via unregister_and_close");
    }

    #[test]
    fn client_tracker_shutdown_drains_and_rejects_new_clients() {
        let tracker = Arc::new(ClientTracker::with_max_clients(4));
        let (a, b) = create_stream_pair().expect("socketpair");
        tracker.register(1, a.as_raw_fd()).expect("register client");

        let t = Arc::clone(&tracker);
        let worker = thread::spawn(move || {
            let mut buf = [0u8; 1];
            // Unblocks with EOF/error once `shutdown_and_wait` shuts down `a`.
            let _ = rustix::io::read(&b, &mut buf);
            t.unregister_and_close(1, a);
        });

        let mut called = false;
        tracker.shutdown_and_wait(|| called = true);
        assert!(called);
        assert!(tracker.is_shutting_down());
        worker.join().expect("worker joined");

        let err = tracker
            .register(2, 1234)
            .expect_err("register after shutdown must fail");
        assert!(err.contains("shutting down"), "got: {err}");
    }
}

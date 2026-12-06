//! Embedded Kumquat GPU server lifecycle, event loop, and per-client resource ownership.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use log::{error, info, warn};
use magma_gpu::util::{
    AsBorrowedDescriptor, Event, Listener, MemoryMapping, WaitContext, WaitTimeout,
};

use crate::bridge::{self, GpuDeviceInfo};
use crate::gpu_registry::GpuRegistry;
use crate::kumquat_client::ClientConnection;
use crate::probe::VulkanDeviceInfo;
use crate::stream_renderer::{GfxstreamRenderer, StreamFence};
use crate::syncobj_registry::SyncobjRegistry;

const CONN_ID_SHUTDOWN: u64 = 0;
const CONN_ID_LISTENER: u64 = 1;
// Keep Kumquat resource handles disjoint from FrameBuffer::genHandleLocked() (1, 2, ...),
// which allocates handles for host-created 2D shm ColorBuffers and composition targets.
const KUMQUAT_ID_BASE: u32 = 0x4000_0000;

pub(crate) struct TrackedResource {
    pub(crate) attached_contexts: BTreeSet<u32>,
    pub(crate) _mapping: Option<MemoryMapping>,
}

struct FenceTable {
    pending: Mutex<BTreeMap<u64, Event>>,
}

pub(crate) struct GpuState {
    pub(crate) renderer: GfxstreamRenderer,
    pub(crate) registry: Arc<GpuRegistry>,
    pub(crate) syncobjs: Arc<SyncobjRegistry>,
    pub(crate) host_caps: u32,
    fences: Arc<FenceTable>,
    next_id: u32,
    pub(crate) resources: BTreeMap<u32, TrackedResource>,
}

pub struct KumquatServer {
    socket_path: PathBuf,
    shutdown_event: Event,
    thread: Option<JoinHandle<()>>,
    gpu_info: GpuDeviceInfo,
}

impl KumquatServer {
    pub fn start(
        socket_path: PathBuf,
        registry: Arc<GpuRegistry>,
        syncobjs: Arc<SyncobjRegistry>,
        vulkan: Option<VulkanDeviceInfo>,
        video_decode: bool,
    ) -> Result<Self, String> {
        let shutdown_event =
            Event::new().map_err(|e| format!("create kumquat shutdown eventfd: {e}"))?;
        let loop_shutdown = shutdown_event
            .try_clone()
            .map_err(|e| format!("clone kumquat shutdown eventfd: {e}"))?;

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<GpuDeviceInfo, String>>(1);
        let thread_path = socket_path.clone();

        let thread = thread::Builder::new()
            .name("rosetta-kumquat".into())
            .spawn(move || {
                match init_kumquat(
                    &thread_path,
                    loop_shutdown,
                    registry,
                    syncobjs,
                    vulkan.as_ref(),
                    video_decode,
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

        let gpu_info = ready_rx
            .recv()
            .map_err(|_| "kumquat thread exited before reporting initialization".to_string())??;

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
    _shutdown_event: Event,
    gpu: GpuState,
    next_conn_id: u64,
    clients: BTreeMap<u64, ClientConnection>,
}

fn init_kumquat(
    socket_path: &PathBuf,
    shutdown_event: Event,
    registry: Arc<GpuRegistry>,
    syncobjs: Arc<SyncobjRegistry>,
    vulkan: Option<&VulkanDeviceInfo>,
    video_decode: bool,
) -> Result<(KumquatRunner, GpuDeviceInfo), String> {
    // Select the hardware EGL/GLES driver inside libgfxstream_backend.so (upstream defaults
    // to SwiftShader when ANDROID_EMU_RENDERER is unset) and disable desktop GL Core Profile
    // via upstream's ANDROID_EGL_ON_EGL switch so native Android GLES drivers use ESSL shaders.
    // When a real hardware Vulkan GPU was probed, pin its physical device index explicitly so
    // gfxstream's version-weighted heuristic cannot prefer a software Vulkan ICD.
    // SAFETY: Called during single-threaded Kumquat initialization before gfxstream spawns threads.
    unsafe {
        std::env::set_var("ANDROID_EMU_RENDERER", "host");
        std::env::set_var("ANDROID_EGL_ON_EGL", "1");
        if let Some(vk) = vulkan {
            std::env::set_var("ANDROID_EMU_VK_GPU_SELECT", vk.device_index.to_string());
        } else {
            std::env::remove_var("ANDROID_EMU_VK_GPU_SELECT");
        }
    }

    let _ = std::fs::remove_file(socket_path);
    let enable_vulkan = vulkan.is_some();
    let zink_capable = vulkan.is_some_and(|v| v.zink_capable);
    let gpu = GpuState::new(
        registry,
        syncobjs,
        enable_vulkan,
        zink_capable,
        video_decode,
    )?;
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
    let mut wait_ctx = WaitContext::new().map_err(|e| format!("kumquat WaitContext::new: {e}"))?;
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
            next_conn_id: CONN_ID_LISTENER + 1,
            clients: BTreeMap::new(),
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
                    self.cleanup_all_clients();
                    return;
                }
                if event.connection_id == CONN_ID_LISTENER {
                    self.accept_client();
                    continue;
                }
                self.handle_client_event(event.connection_id, event.readable, event.hung_up);
            }
        }
        self.cleanup_all_clients();
    }

    fn accept_client(&mut self) {
        match self.listener.accept() {
            Ok(tube) => {
                let id = self.next_conn_id;
                self.next_conn_id += 1;
                let client = ClientConnection::new(tube);
                if let Err(err) = self.wait_ctx.add(id, client.as_borrowed_descriptor()) {
                    warn!("kumquat register client {id} failed: {err}");
                    return;
                }
                self.clients.insert(id, client);
            }
            Err(err) => warn!("kumquat accept failed: {err}"),
        }
    }

    fn handle_client_event(&mut self, conn_id: u64, readable: bool, hung_up: bool) {
        let mut disconnect = false;
        if let Entry::Occupied(mut entry) = self.clients.entry(conn_id) {
            if readable {
                match entry.get_mut().process_messages(&mut self.gpu) {
                    // On SOCK_SEQPACKET, a peer that sends trailing SYNC_DESTROY /
                    // CTX_DESTROY packets and immediately closes triggers EPOLLIN |
                    // EPOLLHUP. Keep draining via level-triggered epoll until recvmsg
                    // returns 0 (EOF) so queued teardown messages are never dropped.
                    Ok(eof) => disconnect = eof,
                    Err(err) => {
                        warn!("kumquat client {conn_id} protocol error: {err}");
                        disconnect = true;
                    }
                }
            } else if hung_up {
                disconnect = true;
            }
            if disconnect {
                let _ = self.wait_ctx.delete(entry.get().as_borrowed_descriptor());
                let client = entry.remove();
                self.gpu.cleanup_contexts(&client.contexts);
            }
        }
    }

    fn cleanup_all_clients(&mut self) {
        let clients = std::mem::take(&mut self.clients);
        for (_, client) in clients {
            let _ = self.wait_ctx.delete(client.as_borrowed_descriptor());
            self.gpu.cleanup_contexts(&client.contexts);
        }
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
    if let Some(signaler) = table
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&fence_id)
    {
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
        registry: Arc<GpuRegistry>,
        syncobjs: Arc<SyncobjRegistry>,
        enable_vulkan: bool,
        zink_capable: bool,
        video_decode: bool,
    ) -> Result<Self, String> {
        let fences = Arc::new(FenceTable {
            pending: Mutex::new(BTreeMap::new()),
        });
        let cookie = Arc::into_raw(Arc::clone(&fences)) as *mut c_void;
        let renderer =
            GfxstreamRenderer::init(cookie, on_gfxstream_fence, drop_fence_cookie, enable_vulkan)?;
        let mut host_caps = crate::kumquat_client::HOST_CAP_GLES;
        if enable_vulkan {
            host_caps |= crate::kumquat_client::HOST_CAP_VULKAN;
        }
        if zink_capable {
            host_caps |= crate::kumquat_client::HOST_CAP_ZINK;
        }
        if video_decode {
            host_caps |= crate::kumquat_client::HOST_CAP_VIDEO_DECODE;
        }
        Ok(Self {
            renderer,
            registry,
            syncobjs,
            host_caps,
            fences,
            next_id: KUMQUAT_ID_BASE,
            resources: BTreeMap::new(),
        })
    }

    pub(crate) fn allocate_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).unwrap_or(KUMQUAT_ID_BASE);
        if self.next_id < KUMQUAT_ID_BASE {
            self.next_id = KUMQUAT_ID_BASE;
        }
        id
    }

    pub(crate) fn insert_pending_fence(&self, fence_id: u64, signaler: Event) {
        self.fences
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(fence_id, signaler);
    }

    pub(crate) fn remove_pending_fence(&self, fence_id: u64) {
        self.fences
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&fence_id);
    }

    pub(crate) fn detach_and_maybe_unref(
        &mut self,
        ctx_id: u32,
        resource_id: u32,
    ) -> Result<(), String> {
        self.renderer.ctx_detach_resource(ctx_id, resource_id);
        let Some(mut res) = self.resources.remove(&resource_id) else {
            return Err(format!("unknown kumquat resource {resource_id}"));
        };
        res.attached_contexts.remove(&ctx_id);
        if res.attached_contexts.is_empty() {
            self.registry.remove_handle(resource_id);
            if res._mapping.is_some() {
                self.renderer.detach_backing(resource_id);
            }
            self.renderer.unref_resource(resource_id);
        } else {
            self.resources.insert(resource_id, res);
        }
        Ok(())
    }

    pub(crate) fn cleanup_contexts(&mut self, contexts: &BTreeSet<u32>) {
        for &ctx_id in contexts {
            let attached_ids: Vec<u32> = self
                .resources
                .iter()
                .filter_map(|(&res_id, res)| {
                    res.attached_contexts.contains(&ctx_id).then_some(res_id)
                })
                .collect();
            for res_id in attached_ids {
                let _ = self.detach_and_maybe_unref(ctx_id, res_id);
            }
            self.renderer.destroy_context(ctx_id);
        }
    }
}

//! Per-client camera stream state: pre-mapped sealed CPU `memfd` slots, persistent zero-alloc
//! `libyuv` scratch buffers, ready FIFO slot queue, and held HW AHB frame references.

use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Mutex;

use asl_dbus::{Errno, errno_to_dbus, io_err_to_dbus};
use asl_dbus_contracts::camera::CAM_STREAM_MODE_CPU_MEMFD;
use asl_foundation::sync::lock_unpoison;
use asl_libyuv::{
    CameraConvertConfig, CameraConvertScratch, OutputPixelFormat, RotationMode, ScaleFilter,
    YuvPlane, convert_android_yuv420_to_output,
};
use asl_media::ahb_pool::AhbTransport;
use asl_media::mmap::RawMmap;
use log::warn;
use rustix::mm::ProtFlags;
use tokio::sync::mpsc;

use crate::hw_pool::HwFrameRef;
use crate::protocol::{NativeCpuFrameMeta, StreamKey};

pub(crate) enum CameraSignal {
    FrameReady {
        slot_index: u32,
        bytes_used: u32,
        width: u32,
        height: u32,
        stride_y: u32,
        stride_uv: u32,
        uv_offset: u32,
        sequence: u32,
        timestamp_ns: i64,
        pool_id: u64,
        buf_id: u64,
        generation: u64,
        fence: Option<OwnedFd>,
    },
    Error {
        error_name: String,
    },
}

pub(crate) struct ClientStreamInner<T: AhbTransport> {
    pub(crate) cpu_slots: HashMap<u32, RawMmap>,
    pub(crate) scratch: CameraConvertScratch,
    pub(crate) ready_queue: VecDeque<u32>,
    pub(crate) held_hw_frames: HashMap<u32, HwFrameRef<T>>,
    pub(crate) sequence: u32,
}

pub(crate) struct ClientStream<T: AhbTransport> {
    pub(crate) client_id: u64,
    pub(crate) key: StreamKey,
    pub(crate) output_format: OutputPixelFormat,
    pub(crate) expected_bytes: usize,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) max_slots: u32,
    pub(crate) signal_tx: mpsc::UnboundedSender<CameraSignal>,
    pub(crate) inner: Mutex<ClientStreamInner<T>>,
}

impl<T: AhbTransport> ClientStream<T> {
    pub(crate) fn register_cpu_slot(
        &self,
        slot_index: u32,
        size: u32,
        fd: &OwnedFd,
    ) -> asl_dbus::Result<()> {
        if self.key.1 != CAM_STREAM_MODE_CPU_MEMFD
            || slot_index >= self.max_slots
            || (size as usize) < self.expected_bytes
        {
            return Err(errno_to_dbus(Errno::EINVAL));
        }
        // SAFETY: `RawMmap::map_sealed_memfd` verifies `F_SEAL_SHRINK | F_SEAL_GROW` and size;
        // V4L2 slot ownership serializes host writes while a slot is queued to `CameraService`.
        let mapping = unsafe {
            RawMmap::map_sealed_memfd(
                fd.as_fd(),
                size as usize,
                ProtFlags::READ | ProtFlags::WRITE,
            )
        }
        .map_err(|err| {
            warn!("camera slot {slot_index} map_sealed_memfd failed: {err}");
            io_err_to_dbus(&err)
        })?;
        lock_unpoison(&self.inner)
            .cpu_slots
            .insert(slot_index, mapping);
        Ok(())
    }

    pub(crate) fn queue_slot(&self, slot_index: u32) {
        if slot_index >= self.max_slots {
            return;
        }
        let mut inner = lock_unpoison(&self.inner);
        // Re-queuing a slot immediately releases any previously held HW AHB frame reference.
        inner.held_hw_frames.remove(&slot_index);
        if !inner.ready_queue.contains(&slot_index) {
            inner.ready_queue.push_back(slot_index);
        }
    }

    pub(crate) fn held_hw_frame(&self, slot_index: u32) -> Option<HwFrameRef<T>> {
        lock_unpoison(&self.inner)
            .held_hw_frames
            .get(&slot_index)
            .cloned()
    }

    pub(crate) fn clear_state(&self) {
        let mut inner = lock_unpoison(&self.inner);
        inner.ready_queue.clear();
        inner.held_hw_frames.clear();
        inner.cpu_slots.clear();
    }

    pub(crate) fn send_error(&self, error_name: String) {
        let _ = self.signal_tx.send(CameraSignal::Error { error_name });
    }

    pub(crate) fn deliver_cpu_frame(
        &self,
        meta: NativeCpuFrameMeta,
        rotation: RotationMode,
        y_plane: YuvPlane,
        u_plane: YuvPlane,
        v_plane: YuvPlane,
    ) {
        let mut inner = lock_unpoison(&self.inner);
        let Some(slot_index) = inner.ready_queue.pop_front() else {
            return;
        };
        let ClientStreamInner {
            cpu_slots,
            scratch,
            ready_queue,
            sequence,
            ..
        } = &mut *inner;
        let Some(mmap) = cpu_slots.get_mut(&slot_index) else {
            warn!(
                "camera {} dropping unregistered CPU slot {slot_index}",
                meta.camera_index
            );
            return;
        };
        let cfg = CameraConvertConfig {
            src_width: meta.src_width as usize,
            src_height: meta.src_height as usize,
            dst_width: self.width as usize,
            dst_height: self.height as usize,
            rotation,
            mirror_horizontal: meta.mirror_h,
            output_format: self.output_format,
            filter: ScaleFilter::Bilinear,
        };
        // SAFETY: `y_plane`/`u_plane`/`v_plane` point into live immutable `DirectByteBuffer`
        // slices disjoint from `mmap`, and `slot_index` is exclusively owned while queued.
        let res = unsafe {
            convert_android_yuv420_to_output(
                y_plane,
                u_plane,
                v_plane,
                cfg,
                scratch,
                mmap.as_mut_slice(),
            )
        };
        match res {
            Ok(layout) => {
                *sequence = sequence.wrapping_add(1);
                let _ = self.signal_tx.send(CameraSignal::FrameReady {
                    slot_index,
                    bytes_used: layout.bytes_written as u32,
                    width: self.width,
                    height: self.height,
                    stride_y: layout.stride_y as u32,
                    stride_uv: layout.stride_uv as u32,
                    uv_offset: layout.uv_offset as u32,
                    sequence: *sequence,
                    timestamp_ns: meta.timestamp_ns,
                    pool_id: 0,
                    buf_id: 0,
                    generation: 0,
                    fence: None,
                });
            }
            Err(err) => {
                warn!(
                    "camera {} CPU convert slot {slot_index} failed: {err}",
                    meta.camera_index
                );
                ready_queue.push_front(slot_index);
            }
        }
    }

    pub(crate) fn deliver_hw_frame(&self, frame: &HwFrameRef<T>, timestamp_ns: i64) {
        let mut inner = lock_unpoison(&self.inner);
        let Some(slot_index) = inner.ready_queue.pop_front() else {
            return;
        };
        inner.held_hw_frames.insert(slot_index, frame.clone());
        inner.sequence = inner.sequence.wrapping_add(1);
        let seq = inner.sequence;
        drop(inner);

        let _ = self.signal_tx.send(CameraSignal::FrameReady {
            slot_index,
            bytes_used: 0,
            width: frame.width,
            height: frame.height,
            stride_y: 0,
            stride_uv: 0,
            uv_offset: 0,
            sequence: seq,
            timestamp_ns,
            pool_id: frame.pool_id,
            buf_id: frame.buf_id,
            generation: frame.frame_gen,
            fence: frame.dup_acquire_fence(),
        });
    }
}

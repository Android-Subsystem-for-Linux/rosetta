//! Thin video-decoder wrapper around `asl_media::image_reader::MediaImageReader` with
//! resolution/usage fallback and stable `(pool_id, buf_id, generation)` slot identity assignment
//! for zero-copy cross-process AHB pool leasing.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use asl_media::ahb_pool::alloc_pool_id;
use asl_media::image_reader::{MediaImageReader, MediaImageReaderConfig, OwnedAImage};
use asl_ndk_compat::ahb::OwnedAhb;
use ndk::hardware_buffer::HardwareBufferUsage;
use ndk::media::image_reader::ImageFormat;

use asl_foundation::sync::MutexUnpoisonExt;

type AhbIdentityKey = (usize, Option<u64>, u32, u32, u32);

struct SlotIdentityTable {
    next_buf_id: u64,
    /// Maps `(ahb_ptr, api31_id, w, h, fmt)` to `(buf_id, pinned_ahb_for_api29_30)`.
    /// Retaining `OwnedAhb` when `ahb.id()` is `None` prevents the OS allocator from recycling
    /// the same `AHardwareBuffer*` address to a different buffer on API 29-30 (pointer ABA).
    by_ahb: HashMap<AhbIdentityKey, (u64, Option<OwnedAhb>)>,
}

/// Decoder output `AImageReader` backed by [`MediaImageReader`].
pub struct DecoderImageReader {
    reader: MediaImageReader,
    pub pool_id: u64,
    pub max_images: usize,
    pub cpu_readable: bool,
    slot_ids: Mutex<SlotIdentityTable>,
    next_generation: AtomicU64,
}

impl DecoderImageReader {
    pub fn new(
        width: i32,
        height: i32,
        max_images: usize,
        cpu_readable: bool,
        ten_bit: bool,
        on_available: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let clamped_w = width.max(16);
        let clamped_h = height.max(16);
        let clamped_pool = max_images.clamp(4, 32) as i32;
        let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(on_available);

        let (reader, actual_format, actual_pool) = create_with_fallback(
            clamped_w,
            clamped_h,
            clamped_pool,
            cpu_readable,
            ten_bit,
            &cb,
        )?;

        Ok(Self {
            reader,
            pool_id: alloc_pool_id(),
            max_images: actual_pool as usize,
            cpu_readable: actual_format == i32::from(ImageFormat::YUV_420_888),
            slot_ids: Mutex::new(SlotIdentityTable {
                next_buf_id: 1,
                by_ahb: HashMap::new(),
            }),
            next_generation: AtomicU64::new(1),
        })
    }

    /// Returns the unowned `ANativeWindow*` handle for `ANativeWindow_toSurface`.
    pub fn native_window_handle(&self) -> Result<u64, String> {
        self.reader.window().map(|nn| nn.as_ptr() as usize as u64)
    }

    pub fn acquire_next_image(&self) -> Result<Option<OwnedAImage>, String> {
        self.reader.acquire_next_image()
    }

    pub fn drain_stale_images(&self) -> usize {
        self.reader.drain_stale_images()
    }

    /// Maps an acquired `AHardwareBuffer` to a stable `(pool_id, buf_id)` slot within this
    /// decoder's pool and allocates a monotonic `generation` counter.
    pub fn assign_slot_identity(&self, ahb: &OwnedAhb) -> (u64, u64, u64) {
        let desc = ahb.describe();
        let key: AhbIdentityKey = (
            ahb.as_ptr() as usize,
            ahb.id(),
            desc.width,
            desc.height,
            desc.format,
        );
        let buf_id = {
            let mut tbl = self.slot_ids.lock_unpoison();
            if let Some(&(existing, _)) = tbl.by_ahb.get(&key) {
                existing
            } else {
                let id = tbl.next_buf_id;
                tbl.next_buf_id += 1;
                let pinned = key.1.is_none().then(|| ahb.clone());
                tbl.by_ahb.insert(key, (id, pinned));
                id
            }
        };
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        (self.pool_id, buf_id, generation)
    }

    /// Returns all `buf_id`s ever assigned by this decoder so teardown can broadcast `Unregister`.
    pub fn registered_buf_ids(&self) -> Vec<u64> {
        self.slot_ids
            .lock_unpoison()
            .by_ahb
            .values()
            .map(|&(id, _)| id)
            .collect()
    }
}

fn create_with_fallback(
    width: i32,
    height: i32,
    pool_size: i32,
    cpu_readable: bool,
    ten_bit: bool,
    cb: &Arc<dyn Fn() + Send + Sync>,
) -> Result<(MediaImageReader, i32, i32), String> {
    let (primary_fmt, primary_usage) = if ten_bit {
        (
            i32::from(ImageFormat::PRIVATE),
            (HardwareBufferUsage::GPU_SAMPLED_IMAGE | HardwareBufferUsage::COMPOSER_OVERLAY).bits(),
        )
    } else {
        let cpu_flag = if cpu_readable {
            HardwareBufferUsage::CPU_READ_OFTEN
        } else {
            HardwareBufferUsage::CPU_READ_RARELY
        };
        (
            i32::from(ImageFormat::YUV_420_888),
            (cpu_flag
                | HardwareBufferUsage::GPU_SAMPLED_IMAGE
                | HardwareBufferUsage::COMPOSER_OVERLAY)
                .bits(),
        )
    };

    let try_open = |fmt: i32, usage: u64, max_images: i32| {
        let cb_clone = Arc::clone(cb);
        MediaImageReader::new(
            MediaImageReaderConfig {
                width,
                height,
                format: fmt,
                usage,
                max_images,
            },
            move || cb_clone(),
        )
    };

    let capped_pool = pool_size.min(16);
    let primary_err = match try_open(primary_fmt, primary_usage, pool_size) {
        Ok(reader) => return Ok((reader, primary_fmt, pool_size)),
        Err(_) if capped_pool < pool_size => {
            match try_open(primary_fmt, primary_usage, capped_pool) {
                Ok(reader) => return Ok((reader, primary_fmt, capped_pool)),
                Err(err) => err,
            }
        }
        Err(err) => err,
    };

    if ten_bit {
        return Err(primary_err);
    }

    let (fb_fmt, fb_usage) = if cpu_readable {
        (
            i32::from(ImageFormat::YUV_420_888),
            (HardwareBufferUsage::CPU_READ_OFTEN | HardwareBufferUsage::GPU_SAMPLED_IMAGE).bits(),
        )
    } else {
        (
            i32::from(ImageFormat::PRIVATE),
            (HardwareBufferUsage::GPU_SAMPLED_IMAGE | HardwareBufferUsage::COMPOSER_OVERLAY).bits(),
        )
    };
    let reader = try_open(fb_fmt, fb_usage, capped_pool)?;
    Ok((reader, fb_fmt, capped_pool))
}

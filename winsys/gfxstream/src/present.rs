use super::native::Buffer;
use std::{error::Error, os::fd::AsRawFd};
use x11rb::{
    connection::{Connection, RequestConnection},
    protocol::{
        Event,
        dri3::ConnectionExt as _,
        present::{self, ConnectionExt as _},
        xproto::{self, ConnectionExt as _},
    },
    rust_connection::RustConnection,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub(super) struct Slot {
    pub buffer: Buffer,
    pub size: (u16, u16),
    pixmap: u32,
    busy: bool,
}

struct Upload {
    gc: u32,
    bytes: Vec<u8>,
}

pub(super) struct Display {
    conn: RustConnection,
    xid: u32,
    depth: u8,
    upload: Option<Upload>,
    size: (u16, u16),
    interval: u32,
    msc: u64,
    serial: u32,
}

impl Display {
    pub fn open(name: &str, xid: u32, copy: bool) -> Result<Self> {
        // A private X connection owns the presentation events. Toolkits retain their
        // complete Xlib event stream even when a render thread blocks on an idle pixmap.
        let (conn, _) = x11rb::connect(Some(name))?;
        conn.change_window_attributes(
            xid,
            &xproto::ChangeWindowAttributesAux::new()
                .event_mask(xproto::EventMask::STRUCTURE_NOTIFY),
        )?
        .check()?;
        let geo = conn.get_geometry(xid)?.reply()?;
        let attrs = conn.get_window_attributes(xid)?.reply()?;
        let setup = conn.setup();
        let visual = setup
            .roots
            .iter()
            .flat_map(|s| &s.allowed_depths)
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == attrs.visual)
            .ok_or("unknown X visual")?;
        if !matches!(geo.depth, 24 | 32)
            || (visual.red_mask, visual.green_mask, visual.blue_mask) != (0xff0000, 0xff00, 0xff)
            || setup.image_byte_order != xproto::ImageOrder::LSB_FIRST
            || !setup
                .pixmap_formats
                .iter()
                .any(|f| f.depth == geo.depth && f.bits_per_pixel == 32)
        {
            return Err(format!(
                "unsupported X11 visual {:#x}, depth {}",
                attrs.visual, geo.depth
            )
            .into());
        }
        let upload = if copy {
            let gc = conn.generate_id()?;
            conn.create_gc(gc, xid, &xproto::CreateGCAux::new())?
                .check()?;
            Some(Upload {
                gc,
                bytes: Vec::new(),
            })
        } else {
            conn.dri3_query_version(1, 0)?.reply()?;
            None
        };
        conn.present_query_version(1, 0)?.reply()?;
        conn.present_select_input(
            conn.generate_id()?,
            xid,
            present::EventMask::IDLE_NOTIFY | present::EventMask::COMPLETE_NOTIFY,
        )?
        .check()?;
        Ok(Self {
            conn,
            xid,
            depth: geo.depth,
            upload,
            size: (geo.width, geo.height),
            interval: 1,
            msc: 0,
            serial: 0,
        })
    }

    pub fn size(&self) -> (u16, u16) {
        self.size
    }

    pub fn slot(&self, mut buffer: Buffer) -> Result<Slot> {
        let (w, h) = self.size;
        let pixmap = self.conn.generate_id()?;
        if self.upload.is_some() {
            self.conn
                .create_pixmap(self.depth, pixmap, self.xid, w, h)?
                .check()?;
        } else {
            let stride = w.checked_mul(4).ok_or("X11 DRI3 stride exceeds 65535")?;
            self.conn
                .dri3_pixmap_from_buffer(
                    pixmap,
                    self.xid,
                    u32::from(stride) * u32::from(h),
                    w,
                    h,
                    stride,
                    self.depth,
                    32,
                    buffer.dmabuf()?,
                )?
                .check()?;
        }
        Ok(Slot {
            buffer,
            size: self.size,
            pixmap,
            busy: false,
        })
    }

    pub fn release(&self, slot: &Slot) -> Result<()> {
        self.conn.free_pixmap(slot.pixmap)?.check()?;
        Ok(())
    }

    pub fn interval(&mut self, value: i32) {
        self.interval = value.max(0) as u32;
    }

    pub fn available(&mut self, slots: &mut [Slot], current: usize) -> Result<usize> {
        while let Some(e) = self.conn.poll_for_event()? {
            self.event(e, slots)?;
        }
        loop {
            if let Some(i) = slots
                .iter()
                .enumerate()
                .position(|(i, s)| i != current && !s.busy)
            {
                return Ok(i);
            }
            if slots.len() < 3 {
                return Ok(slots.len());
            }
            let event = self.conn.wait_for_event()?;
            self.event(event, slots)?;
        }
    }

    fn event(&mut self, event: Event, slots: &mut [Slot]) -> Result<()> {
        match event {
            Event::ConfigureNotify(e) => self.size = (e.width, e.height),
            Event::DestroyNotify(_) => {
                return Err(format!("X11 window {:#x} was destroyed", self.xid).into());
            }
            Event::PresentIdleNotify(e) => {
                if let Some(s) = slots.iter_mut().find(|s| s.pixmap == e.pixmap) {
                    s.busy = false;
                }
            }
            Event::PresentCompleteNotify(e) => self.msc = self.msc.max(e.msc),
            Event::Error(e) => return Err(format!("X11 presentation error {e:?}").into()),
            _ => {}
        }
        Ok(())
    }

    pub fn submit(&mut self, slot: &mut Slot, fence: Option<std::os::fd::OwnedFd>) -> Result<()> {
        if let Some(fence) = fence {
            let mut poll = libc::pollfd {
                fd: fence.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            loop {
                // SAFETY: one initialized descriptor is live throughout poll, including EINTR retries.
                if unsafe { libc::poll(&mut poll, 1, -1) } >= 0 {
                    break;
                }
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e.into());
                }
            }
            if poll.revents & (libc::POLLERR | libc::POLLNVAL | libc::POLLHUP) != 0 {
                return Err(format!("gfxstream release fence returned {:#x}", poll.revents).into());
            }
        }
        if slot.size != self.size {
            // The toolkit may already have handled ConfigureNotify while EGL still
            // owned the old back buffer. Its replacement is now ready for a full redraw.
            self.conn.clear_area(true, self.xid, 0, 0, 0, 0)?;
            self.conn.flush()?;
            return Ok(());
        }
        if let Some(upload) = &mut self.upload {
            let (w, h) = slot.size;
            let pixels = slot.buffer.pixels()?;
            let stride = usize::from(w) * 4;
            let rows = ((self.conn.maximum_request_bytes() - 32) / stride).min(usize::from(h));
            if rows == 0 {
                return Err("X11 request size cannot fit one scanline".into());
            }
            for (i, chunk) in pixels.chunks(rows * stride).enumerate() {
                // RGBA8 is GLES-renderable. An X11 ZPixmap with these visual masks uses BGRA bytes.
                upload.bytes.resize(chunk.len(), 0);
                for (src, dst) in chunk
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(upload.bytes.as_chunks_mut::<4>().0)
                {
                    dst.copy_from_slice(&[src[2], src[1], src[0], src[3]]);
                }
                self.conn.put_image(
                    xproto::ImageFormat::Z_PIXMAP,
                    slot.pixmap,
                    upload.gc,
                    w,
                    (chunk.len() / stride) as _,
                    0,
                    (i * rows).try_into()?,
                    0,
                    self.depth,
                    &upload.bytes,
                )?;
            }
        }
        self.serial = self.serial.wrapping_add(1);
        let options = if self.interval == 0 {
            u32::from(present::Option::ASYNC)
        } else {
            0
        };
        self.msc = self.msc.saturating_add(self.interval.into());
        self.conn.present_pixmap(
            self.xid,
            slot.pixmap,
            self.serial,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            options,
            self.msc,
            0,
            0,
            &[],
        )?;
        slot.busy = true;
        self.conn.flush()?;
        Ok(())
    }
}

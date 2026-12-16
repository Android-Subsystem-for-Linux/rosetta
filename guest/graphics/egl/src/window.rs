use crate::{
    gbm::GbmWindow,
    native,
    wayland::{Display, Slot},
};
use std::{error::Error, ffi::c_void, ops::RangeInclusive};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct WaylandWindow {
    display: Display,
    slots: Vec<Slot>,
    native: native::Window,
    current: usize,
    frame_seq: u64,
    failed: bool,
    interval_bounds: RangeInclusive<i32>,
}

// SAFETY: all stateful operations run under the owning EGL surface's mutex.
unsafe impl Send for WaylandWindow {}

impl WaylandWindow {
    fn new(
        wl_display: *mut c_void,
        wl_egl_window: *mut c_void,
        interval_bounds: RangeInclusive<i32>,
    ) -> Result<Self> {
        let display = Display::open(wl_display, wl_egl_window)?;
        let size = display.size();
        let linear = display.prefer_linear();
        let mut native = native::Window::new(size.0, size.1)?;
        let mut first = display.slot(native.allocate(size, linear)?, size)?;
        native.queue(&mut first.buffer);
        let mut window = Self {
            display,
            slots: vec![first],
            native,
            current: 0,
            frame_seq: 0,
            failed: false,
            interval_bounds,
        };
        window.interval(1);
        Ok(window)
    }

    fn handle(&mut self) -> usize {
        self.native.handle()
    }

    fn interval(&mut self, value: i32) {
        self.display
            .interval(value.clamp(*self.interval_bounds.start(), *self.interval_bounds.end()));
    }

    fn buffer_age(&self) -> i32 {
        let slot = &self.slots[self.current];
        crate::logic::compute_buffer_age(
            self.frame_seq,
            slot.last_submitted,
            slot.size == self.display.size(),
        )
    }

    fn swap(&mut self, damage: Option<&[i32]>, backend_swap: impl FnOnce() -> bool) -> Result<()> {
        if self.failed {
            return Err("the presentation surface was lost".into());
        }
        let result = self.next_frame(damage, backend_swap);
        self.failed = result.is_err();
        result
    }

    fn next_frame(
        &mut self,
        damage: Option<&[i32]>,
        backend_swap: impl FnOnce() -> bool,
    ) -> Result<()> {
        let next = self.display.available(&mut self.slots, self.current)?;
        let size = self.display.size();
        let linear = self.display.prefer_linear();
        if next == self.slots.len() {
            self.slots.push(
                self.display
                    .slot(self.native.allocate(size, linear)?, size)?,
            );
        } else if self.slots[next].size != size {
            let new = self
                .display
                .slot(self.native.allocate(size, linear)?, size)?;
            self.display.release(&self.slots[next]);
            self.slots[next] = new;
        }
        // gfxstream queues the completed draw buffer and dequeues its successor in
        // one eglSwapBuffers call. Only the submitted buffer remains in the native queue.
        self.native.queue(&mut self.slots[next].buffer);
        if !backend_swap() {
            return Err("gfxstream eglSwapBuffers failed".into());
        }
        self.frame_seq = self.frame_seq.saturating_add(1);
        let submitted = &mut self.slots[self.current];
        submitted.last_submitted = Some(self.frame_seq);
        let fence = self.native.take(&mut submitted.buffer)?;
        self.current = next;
        self.display.submit(submitted, fence, damage)
    }
}

impl Drop for WaylandWindow {
    fn drop(&mut self) {
        for slot in &self.slots {
            self.display.release(slot);
        }
    }
}

enum WindowKind {
    Wayland(WaylandWindow),
    Gbm(GbmWindow),
}

pub(crate) struct Window(WindowKind);

impl Window {
    pub fn new(
        wl_display: *mut c_void,
        wl_egl_window: *mut c_void,
        interval_bounds: RangeInclusive<i32>,
    ) -> Result<Self> {
        Ok(Self(WindowKind::Wayland(WaylandWindow::new(
            wl_display,
            wl_egl_window,
            interval_bounds,
        )?)))
    }

    pub fn new_gbm(gbm_surface: *mut c_void) -> Result<Self> {
        Ok(Self(WindowKind::Gbm(GbmWindow::new(gbm_surface)?)))
    }

    pub fn handle(&mut self) -> usize {
        match &mut self.0 {
            WindowKind::Wayland(w) => w.handle(),
            WindowKind::Gbm(w) => w.handle(),
        }
    }

    pub fn interval(&mut self, value: i32) {
        if let WindowKind::Wayland(w) = &mut self.0 {
            w.interval(value);
        }
    }

    pub fn buffer_age(&self) -> i32 {
        match &self.0 {
            WindowKind::Wayland(w) => w.buffer_age(),
            WindowKind::Gbm(w) => w.buffer_age(),
        }
    }

    pub fn swap(
        &mut self,
        damage: Option<&[i32]>,
        backend_swap: impl FnOnce() -> bool,
    ) -> Result<()> {
        match &mut self.0 {
            WindowKind::Wayland(w) => w.swap(damage, backend_swap),
            WindowKind::Gbm(w) => w.swap(backend_swap),
        }
    }
}

use crate::{
    native,
    present::{Display, Slot},
};
use std::error::Error;
type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub(crate) struct Window {
    display: Display,
    slots: Vec<Slot>,
    native: native::Window,
    current: usize,
    failed: bool,
}

impl Window {
    pub fn new(display: &str, xid: u32) -> Result<Self> {
        let copy = match std::env::var("WINSYS_X11_PRESENT").as_deref() {
            Ok("dri3") | Err(std::env::VarError::NotPresent) => false,
            Ok("ximage") => true,
            val => return Err(format!("invalid WINSYS_X11_PRESENT {val:?}").into()),
        };
        let display = Display::open(display, xid, copy)?;
        let (w, h) = display.size();
        let mut native = native::Window::new(w, h, copy)?;
        let mut first = display.slot(native.allocate((w, h))?)?;
        native.queue(&mut first.buffer);
        Ok(Self {
            display,
            slots: vec![first],
            native,
            current: 0,
            failed: false,
        })
    }

    pub fn handle(&mut self) -> usize {
        self.native.handle()
    }
    pub fn interval(&mut self, value: i32) {
        self.display.interval(value);
    }

    pub fn swap(&mut self, backend_swap: impl FnOnce() -> bool) -> Result<()> {
        if self.failed {
            return Err("the presentation surface was lost".into());
        }
        let result = self.next_frame(backend_swap);
        self.failed = result.is_err();
        result
    }

    fn next_frame(&mut self, backend_swap: impl FnOnce() -> bool) -> Result<()> {
        let next = self.display.available(&mut self.slots, self.current)?;
        let size = self.display.size();
        if next == self.slots.len() {
            self.slots
                .push(self.display.slot(self.native.allocate(size)?)?);
        } else if self.slots[next].size != size {
            let new = self.display.slot(self.native.allocate(size)?)?;
            self.display.release(&self.slots[next])?;
            self.slots[next] = new;
        }
        // gfxstream queues the completed draw buffer and dequeues its successor in
        // one eglSwapBuffers call. Only the submitted buffer remains in the native queue.
        self.native.queue(&mut self.slots[next].buffer);
        if !backend_swap() {
            return Err("gfxstream eglSwapBuffers failed".into());
        }
        let submitted = &mut self.slots[self.current];
        let fence = self.native.take(&mut submitted.buffer)?;
        self.current = next;
        self.display.submit(submitted, fence)
    }
}

use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(super) struct Sender {
    done: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<Result<usize, i32>>>,
}

impl Sender {
    pub fn start(owner: libc::pthread_t) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&done);
        let join = thread::spawn(move || {
            let mut sent = 0;
            while !stop.load(Ordering::Acquire) {
                // owner线程仍在run/本测试函数中，且在退出前必先stop+join。
                // 是这个实际活期屏障封TID重用；pthread仍joinable本身不提供它。
                let error = unsafe { libc::pthread_kill(owner, libc::SIGTRAP) };
                if error != 0 {
                    return Err(error);
                }
                sent += 1;
                thread::sleep(Duration::from_millis(1));
            }
            Ok(sent)
        });
        Self {
            done,
            join: Some(join),
        }
    }

    pub fn stop(mut self) -> usize {
        self.done.store(true, Ordering::Release);
        self.join.take().unwrap().join().unwrap().unwrap()
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            // 也在异常退出时维持目标线程的活期；不在panic中再因sender错误panic。
            let _ = join.join();
        }
    }
}

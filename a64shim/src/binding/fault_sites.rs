//! 变换代码的访存点到客体指令映射；故障侧只做原子读取。

use core::{
    ptr,
    sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering},
};

const PAGE_BYTES: u64 = 4096;
const SITES_PER_PAGE: usize = 64;

struct Site {
    code_pc: AtomicU64,
    source_pc: AtomicU64,
    metadata: AtomicU64,
}

impl Site {
    const fn empty() -> Self {
        Self {
            code_pc: AtomicU64::new(0),
            source_pc: AtomicU64::new(0),
            metadata: AtomicU64::new(0),
        }
    }
}

struct Page {
    base: u64,
    next: *mut Page,
    len: AtomicUsize,
    sites: [Site; SITES_PER_PAGE],
}

// 发布后仅 len 和 sites 中的原子字段变化；节点永不回收。
unsafe impl Send for Page {}
unsafe impl Sync for Page {}

static HEAD: AtomicPtr<Page> = AtomicPtr::new(ptr::null_mut());

#[derive(Clone, Copy)]
pub(crate) struct FaultSite {
    pub source_pc: u64,
    pub scratch_a: usize,
    pub scratch_b: usize,
    pub access_bytes: u64,
    pub write: bool,
}

fn reserve(base: u64) -> &'static Site {
    loop {
        let mut current = HEAD.load(Ordering::Acquire);
        while !current.is_null() {
            let page = unsafe { &*current };
            if page.base == base {
                let mut len = page.len.load(Ordering::Acquire);
                while len < SITES_PER_PAGE {
                    match page.len.compare_exchange_weak(
                        len,
                        len + 1,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => return &page.sites[len],
                        Err(actual) => len = actual,
                    }
                }
            }
            current = page.next;
        }
        let head = HEAD.load(Ordering::Acquire);
        let candidate = Box::into_raw(Box::new(Page {
            base,
            next: head,
            len: AtomicUsize::new(0),
            sites: [const { Site::empty() }; SITES_PER_PAGE],
        }));
        if HEAD
            .compare_exchange(head, candidate, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            unsafe { drop(Box::from_raw(candidate)) };
        }
    }
}

pub(super) fn record(code_pc: u64, site: FaultSite) {
    assert_eq!(code_pc & 3, 0);
    assert!(site.scratch_a < 31 && site.scratch_b < 31 && site.access_bytes <= 64);
    let slot = reserve(code_pc & !(PAGE_BYTES - 1));
    let metadata = (site.scratch_a as u64)
        | ((site.scratch_b as u64) << 5)
        | (site.access_bytes << 10)
        | (u64::from(site.write) << 17);
    slot.source_pc.store(site.source_pc, Ordering::Relaxed);
    slot.metadata.store(metadata, Ordering::Relaxed);
    slot.code_pc.store(code_pc, Ordering::Release);
}

pub(crate) fn lookup(code_pc: u64) -> Option<FaultSite> {
    let base = code_pc & !(PAGE_BYTES - 1);
    let mut current = HEAD.load(Ordering::Acquire);
    while !current.is_null() {
        let page = unsafe { &*current };
        if page.base == base {
            let len = page.len.load(Ordering::Acquire).min(SITES_PER_PAGE);
            for slot in page.sites[..len].iter().rev() {
                if slot.code_pc.load(Ordering::Acquire) == code_pc {
                    let metadata = slot.metadata.load(Ordering::Relaxed);
                    return Some(FaultSite {
                        source_pc: slot.source_pc.load(Ordering::Relaxed),
                        scratch_a: (metadata & 31) as usize,
                        scratch_b: ((metadata >> 5) & 31) as usize,
                        access_bytes: (metadata >> 10) & 127,
                        write: metadata & (1 << 17) != 0,
                    });
                }
            }
        }
        current = page.next;
    }
    None
}

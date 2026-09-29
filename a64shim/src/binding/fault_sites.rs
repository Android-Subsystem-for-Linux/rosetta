//! 变换代码的访存点到客体指令映射；故障侧只做原子读取。
//!
//! lookup 运行在 Gum exceptor 的信号上下文：全程只读原子量、不加锁、
//! 不分配、不做任何线程惰性初始化。record 运行在普通变换线程上下文，
//! 允许 CAS 循环与页分配。节点终身不回收，故读取端无需任何回收机制。

use core::{
    ptr,
    sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering},
};

const PAGE_BYTES: u64 = 4096;
const SITES_PER_PAGE: usize = 64;

// 表项粒度为 4 KiB 客体代码页;单地址空间实测代码量级约 1-2k 页
// (测试件 + glibc),桶数留一个数量级裕度,线性探测期望探测约 1.1 次。
// 静态数组 demand-zero,不占驻留内存。
const BUCKET_BITS: u32 = 14;
const BUCKETS: usize = 1 << BUCKET_BITS;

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
    // 同基址溢出链,头插;查找时从新到旧。
    next: *mut Page,
    len: AtomicUsize,
    sites: [Site; SITES_PER_PAGE],
}

// 发布后仅 len 和 sites 中的原子字段变化;节点永不回收。
unsafe impl Send for Page {}
unsafe impl Sync for Page {}

struct Bucket {
    // 0 表示空桶;代码页基址是宿主地址,永不为 0。
    base: AtomicU64,
    pages: AtomicPtr<Page>,
}

impl Bucket {
    const fn empty() -> Self {
        Self {
            base: AtomicU64::new(0),
            pages: AtomicPtr::new(ptr::null_mut()),
        }
    }
}

static TABLE: [Bucket; BUCKETS] = [const { Bucket::empty() }; BUCKETS];
// 桶探测全满时的兜底链表(理论不可达;退化不致命)。
static OVERFLOW: AtomicPtr<Page> = AtomicPtr::new(ptr::null_mut());

#[derive(Clone, Copy)]
pub(crate) struct FaultSite {
    pub source_pc: u64,
    pub kind: FaultKind,
}

#[derive(Clone, Copy)]
pub(crate) enum FaultKind {
    Memory {
        scratch_a: usize,
        scratch_b: usize,
        // run 模式的第三钉住寄存器;31 表示无。
        scratch_c: usize,
        access_bytes: u64,
        write: bool,
    },
    Bounds {
        write: bool,
    },
    Unsupported,
    Code,
}

fn bucket_of(base: u64) -> &'static [Bucket] {
    let hash = (base >> 12).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - BUCKET_BITS);
    &TABLE[hash as usize..]
}

fn new_page(next: *mut Page) -> *mut Page {
    Box::into_raw(Box::new(Page {
        next,
        len: AtomicUsize::new(0),
        sites: [const { Site::empty() }; SITES_PER_PAGE],
    }))
}

/// 在页(链)上占一个空槽;同基址页链中任一页不满即使用,全满才新开页。
fn claim_site(base: u64) -> &'static Site {
    for bucket in bucket_of(base).iter().chain(TABLE.iter()) {
        let current = bucket.base.load(Ordering::Acquire);
        if current == 0 {
            // 空桶:认领基址。认领与挂页之间的窗口里 lookup 不可能命中
            // 该桶——页的首次 record 先于该页任何代码块的发布与执行。
            match bucket.base.compare_exchange(0, base, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    let page = new_page(ptr::null_mut());
                    bucket.pages.store(page, Ordering::Release);
                }
                Err(actual) => {
                    if actual != base {
                        continue;
                    }
                }
            }
        } else if current != base {
            continue;
        }
        // 桶已属于该基址:沿页链找未满页。
        let mut page = bucket.pages.load(Ordering::Acquire);
        while !page.is_null() {
            let node = unsafe { &*page };
            let mut len = node.len.load(Ordering::Acquire);
            while len < SITES_PER_PAGE {
                match node.len.compare_exchange_weak(
                    len,
                    len + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return &node.sites[len],
                    Err(actual) => len = actual,
                }
            }
            page = node.next;
        }
        // 全部满:新页头插。
        let fresh = new_page(ptr::null_mut());
        let mut head = bucket.pages.load(Ordering::Acquire);
        loop {
            unsafe { (*fresh).next = head };
            match bucket.pages.compare_exchange_weak(head, fresh, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(actual) => head = actual,
            }
        }
        return claim_site(base);
    }
    // 表满:退入兜底链表。
    let mut head = OVERFLOW.load(Ordering::Acquire);
    loop {
        let mut page = head;
        while !page.is_null() {
            let node = unsafe { &*page };
            let mut len = node.len.load(Ordering::Acquire);
            while len < SITES_PER_PAGE {
                match node.len.compare_exchange_weak(
                    len,
                    len + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return &node.sites[len],
                    Err(actual) => len = actual,
                }
            }
            page = node.next;
        }
        let fresh = new_page(head);
        match OVERFLOW.compare_exchange_weak(head, fresh, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => head = fresh,
            Err(actual) => head = actual,
        }
    }
}

pub(super) fn record(code_pc: u64, site: FaultSite) {
    assert_eq!(code_pc & 3, 0);
    let metadata = match site.kind {
        FaultKind::Memory {
            scratch_a,
            scratch_b,
            scratch_c,
            access_bytes,
            write,
        } => {
            assert!(scratch_a < 31 && scratch_b < 31 && access_bytes <= 1 << 20);
            assert!(scratch_c <= 31);
            ((scratch_a as u64) << 2)
                | ((scratch_b as u64) << 7)
                | ((scratch_c as u64) << 33)
                | (access_bytes << 12)
                | (u64::from(write) << 32)
        }
        FaultKind::Bounds { write } => 1 | (u64::from(write) << 32),
        FaultKind::Unsupported => 2,
        FaultKind::Code => 3,
    };
    let base = code_pc & !(PAGE_BYTES - 1);
    // 先去重:同一代码地址重译时复用旧槽。JIT/dynarec 场景热点页被反复
    // 重译,若只追加,页链无界增长、认领与查找随之退化;去重后页链上界
    // 为页内指令数,认领与查找都有界。
    for bucket in bucket_of(base).iter().chain(TABLE.iter()) {
        let current = bucket.base.load(Ordering::Acquire);
        if current == 0 {
            break;
        }
        if current != base {
            continue;
        }
        let mut page = bucket.pages.load(Ordering::Acquire);
        while !page.is_null() {
            let node = unsafe { &*page };
            let len = node.len.load(Ordering::Acquire).min(SITES_PER_PAGE);
            for slot in &node.sites[..len] {
                if slot.code_pc.load(Ordering::Acquire) == code_pc {
                    slot.source_pc.store(site.source_pc, Ordering::Relaxed);
                    slot.metadata.store(metadata, Ordering::Relaxed);
                    return;
                }
            }
            page = node.next;
        }
        break;
    }
    let slot = claim_site(base);
    slot.source_pc.store(site.source_pc, Ordering::Relaxed);
    slot.metadata.store(metadata, Ordering::Relaxed);
    slot.code_pc.store(code_pc, Ordering::Release);
}

fn lookup_page(page: &Page, code_pc: u64) -> Option<FaultSite> {
    let len = page.len.load(Ordering::Acquire).min(SITES_PER_PAGE);
    for slot in page.sites[..len].iter().rev() {
        if slot.code_pc.load(Ordering::Acquire) == code_pc {
            let metadata = slot.metadata.load(Ordering::Relaxed);
            let kind = match metadata & 3 {
                0 => FaultKind::Memory {
                    scratch_a: ((metadata >> 2) & 31) as usize,
                    scratch_b: ((metadata >> 7) & 31) as usize,
                    scratch_c: ((metadata >> 33) & 31) as usize,
                    access_bytes: (metadata >> 12) & ((1 << 20) - 1),
                    write: metadata & (1 << 32) != 0,
                },
                1 => FaultKind::Bounds {
                    write: metadata & (1 << 32) != 0,
                },
                2 => FaultKind::Unsupported,
                3 => FaultKind::Code,
                _ => unreachable!(),
            };
            return Some(FaultSite {
                source_pc: slot.source_pc.load(Ordering::Relaxed),
                kind,
            });
        }
    }
    None
}

pub(crate) fn lookup(code_pc: u64) -> Option<FaultSite> {
    let base = code_pc & !(PAGE_BYTES - 1);
    for bucket in bucket_of(base).iter().chain(TABLE.iter()) {
        let current = bucket.base.load(Ordering::Acquire);
        if current == 0 {
            break;
        }
        if current == base {
            let mut page = bucket.pages.load(Ordering::Acquire);
            while !page.is_null() {
                if let Some(site) = lookup_page(unsafe { &*page }, code_pc) {
                    return Some(site);
                }
                page = unsafe { &*page }.next;
            }
            return None;
        }
    }
    let mut page = OVERFLOW.load(Ordering::Acquire);
    while !page.is_null() {
        if let Some(site) = lookup_page(unsafe { &*page }, code_pc) {
            return Some(site);
        }
        page = unsafe { &*page }.next;
    }
    None
}

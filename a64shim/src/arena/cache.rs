//! 块发射物的持久缓存。只存语义重定位和逻辑偏移,不存进程指针。
#![forbid(unsafe_code)]

use crate::{abi::GuestPc, translate::Emission};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::{Arc, Mutex}};
#[cfg(feature = "probe")]
use std::{fs::{self, File, OpenOptions}, io::Write, path::{Path, PathBuf}, sync::atomic::{AtomicU64, Ordering}};
#[cfg(any(feature = "probe", target_os = "android"))]
use std::io::Read;
use zerocopy::{
    FromBytes, Immutable, IntoBytes, KnownLayout,
    byteorder::{LittleEndian, U32, U64},
};

const MAGIC: [u8; 8] = *b"A64DBT07";
const FORMAT: u32 = 7;
const MAX_PACKED: u64 = 16 << 20;
const MAX_RAW: u64 = 64 << 20;
#[cfg(feature = "probe")]
static TEMPORARY_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CacheKey {
    pub source: u128,
    pub translator: u128,
    pub configuration: u128,
    pub page_offset: u16,
}

/// 外层键绑定整页,内层键仍绑定本次编译输入和入口契约。跨页源码改变
/// 会让内层键失配,不能因首页相同而接受旧独占区域。
#[derive(Clone, Copy, Debug)]
pub struct DiskKey {
    pub page: CacheKey,
    pub block: CacheKey,
}
impl DiskKey {
    pub fn new(block: CacheKey, page: &[u8]) -> Self {
        Self { page: CacheKey { source: xxhash_rust::xxh3::xxh3_128(page),
            page_offset: 0, ..block }, block }
    }
}
impl From<CacheKey> for DiskKey {
    fn from(block: CacheKey) -> Self { Self { page: CacheKey { page_offset: 0, ..block }, block } }
}

#[derive(Default)]
struct Resident {
    pages: BTreeMap<CacheKey, CachedPage>,
    clock: u64,
    bytes: usize,
}
struct CachedPage {
    entries: BTreeMap<u16, (CacheKey, Arc<Emission>)>,
    touched: u64,
}
impl CachedPage {
    fn bytes(&self) -> usize {
        256 + self.entries.values().map(|(_, emission)| {
            std::mem::size_of::<Emission>() + emission.code.capacity() * 4
                + emission.source_words.capacity() * 4
                + emission.relocations.capacity() * std::mem::size_of::<crate::translate::Relocation>()
                + emission.exits.capacity() * std::mem::size_of::<crate::translate::Exit>()
                + emission.fault_recipes.capacity() * std::mem::size_of::<crate::translate::FaultRecipe>()
                + emission.fault_recipes.iter().map(|recipe| recipe.vector_spills.capacity() * 8).sum::<usize>()
        }).sum::<usize>()
    }
}
impl Resident {
    fn touch(&mut self, key: CacheKey) {
        self.clock += 1;
        if let Some(page) = self.pages.get_mut(&key) { page.touched = self.clock; }
    }
    fn trim(&mut self) {
        while self.bytes > 64 << 20 || self.pages.len() > 4096 {
            let Some(key) = self.pages.iter().min_by_key(|(_, page)| page.touched).map(|(key, _)| *key) else { break; };
            self.bytes -= self.pages.remove(&key).unwrap().bytes();
        }
    }
    fn claim(&mut self, key: CacheKey) -> bool {
        self.touch(key);
        if self.pages.contains_key(&key) { return false; }
        self.pages.insert(key, CachedPage { entries: BTreeMap::new(), touched: self.clock });
        self.bytes += 256;
        self.trim();
        true
    }
    fn selected(&mut self, key: DiskKey, pc: GuestPc) -> Option<Emission> {
        self.touch(key.page);
        let (saved, emission) = self.pages.get(&key.page)?.entries.get(&key.block.page_offset)?;
        if *saved != key.block { return None; }
        let mut emission = (**emission).clone();
        emission.rebase(pc);
        Some(emission)
    }
    fn merge(&mut self, key: CacheKey, entries: impl IntoIterator<Item = (CacheKey, Arc<Emission>)>, replace: bool) -> bool {
        self.claim(key);
        let page = self.pages.get_mut(&key).expect("新页面已登记");
        let before = page.bytes();
        let mut changed = false;
        for (entry, emission) in entries {
            if page.entries.get(&entry.page_offset).is_some_and(|(old, old_emission)|
                !replace || (*old == entry && old_emission.source_words == emission.source_words)) { continue; }
            page.entries.insert(entry.page_offset, (entry, emission)); changed = true;
        }
        self.bytes = self.bytes - before + page.bytes();
        self.trim();
        changed
    }
}

#[cfg(all(test, feature = "probe"))]
mod tests {
    use super::*;
    use crate::{arena::table::Geometry, translate::{EntryContract, block}};

    #[test]
    fn portable_codec_without_filesystem() {
        let cache = DiskCache {
            root: PathBuf::new(), budget: 0, minimum_words: 0,
            resident: Mutex::new(Resident::default()),
            #[cfg(target_os = "android")]
            host: None,
        };
        let pc = GuestPc(0x10004);
        let words = [0x10000000, 0x14000001];
        let emission = block::compile(pc, &words, EntryContract::canonical(None),
            Geometry::for_capacity(1 << 40).unwrap()).unwrap();
        let source: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let key = CacheKey::new(&source, 1, 2, pc);
        let (header, packed) = cache.encode_record(key, &emission).unwrap().unwrap();
        let mut bytes = header.as_bytes().to_vec(); bytes.extend_from_slice(&packed);
        let target = GuestPc(0x20004);
        let loaded = cache.decode(key, target, &bytes).unwrap().unwrap();
        let mut expected = emission.clone(); expected.rebase(target);
        assert_eq!(loaded.code, expected.code);
        assert_eq!(loaded.relocations, expected.relocations);
        assert_eq!(loaded.exits, expected.exits);
        assert!(cache.decode(CacheKey { configuration: 3, ..key }, target, &bytes).unwrap().is_none());
        *bytes.last_mut().unwrap() ^= 1;
        assert!(cache.decode(key, target, &bytes).unwrap().is_none());
        *bytes.last_mut().unwrap() ^= 1;
        bytes[16..24].copy_from_slice(&(MAX_RAW + 1).to_le_bytes());
        let digest: [u8; 32] = Sha256::digest(&bytes[..96]).into();
        bytes[96..128].copy_from_slice(&digest);
        assert!(cache.decode(key, target, &bytes).unwrap().is_none());
    }

    #[test]
    fn portable_record_rebases_and_rejects_corruption_and_oversized_header() {
        let root = std::env::temp_dir().join(format!("rosetta-cache-{}-{}", std::process::id(),
            TEMPORARY_ID.fetch_add(1, Ordering::Relaxed)));
        let cache = DiskCache::new(root.clone(), 1 << 20, 0).unwrap();
        let pc = GuestPc(0x10004);
        let words = [0x10000000, 0x14000001]; // ADR 与可重定位的直接出口。
        let emission = block::compile(pc, &words, EntryContract::canonical(None),
            Geometry::for_capacity(1 << 40).unwrap()).unwrap();
        let source: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let key = CacheKey::new(&source, 1, 2, pc);
        let emission = Arc::new(emission);
        cache.store_batch([(key.into(), &emission)]).unwrap();
        let target = GuestPc(0x20004);
        let loaded = DiskCache::new(root.clone(), 1 << 20, 0).unwrap().load(key, target).unwrap().unwrap();
        let mut expected = (*emission).clone(); expected.rebase(target);
        assert_eq!(loaded.code, expected.code);
        assert_eq!(loaded.guest_pc, expected.guest_pc);
        assert_eq!(loaded.relocations, expected.relocations);
        assert_eq!(loaded.exits, expected.exits);
        let path = root.join(DiskKey::from(key).page.name());
        let original = fs::read(&path).unwrap();
        let mut broken = original.clone(); *broken.last_mut().unwrap() ^= 1;
        fs::write(&path, broken).unwrap();
        assert!(DiskCache::new(root.clone(), 1 << 20, 0).unwrap().load(key, target).unwrap().is_none());
        let mut oversized = original;
        oversized[16..24].copy_from_slice(&(MAX_RAW + 1).to_le_bytes());
        let digest: [u8; 32] = Sha256::digest(&oversized[..96]).into();
        oversized[96..128].copy_from_slice(&digest);
        fs::write(&path, oversized).unwrap();
        assert!(DiskCache::new(root.clone(), 1 << 20, 0).unwrap().load(key, target).unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn page_record_loads_multiple_entries_once_and_checks_the_cross_page_input_key() {
        let root = std::env::temp_dir().join(format!("rosetta-page-{}-{}", std::process::id(),
            TEMPORARY_ID.fetch_add(1, Ordering::Relaxed)));
        let writer = DiskCache::new(root.clone(), 1 << 20, 0).unwrap();
        let mut page = vec![0u32; 1024];
        page[1..3].copy_from_slice(&[0x10000000, 0xd4000001]);
        page[8..10].copy_from_slice(&[0x91000842, 0xd4000001]);
        let page: Vec<u8> = page.iter().flat_map(|word| word.to_le_bytes()).collect();
        let mut entries = Vec::new();
        for (offset, words) in [(4, [0x10000000, 0xd4000001]), (32, [0x91000842, 0xd4000001])] {
            let pc = GuestPc(0x10000 + offset);
            let emission = Arc::new(block::compile(pc, &words, EntryContract::canonical(None),
                Geometry::for_capacity(1 << 40).unwrap()).unwrap());
            let source: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
            entries.push((DiskKey::new(CacheKey::new(&source, 1, 2, pc), &page), emission));
        }
        assert_eq!(entries[0].0.page, entries[1].0.page);
        assert_eq!(writer.store_batch(entries.iter().map(|(key, emission)| (*key, emission))).unwrap(), 1);
        let reader = DiskCache::new(root.clone(), 1 << 20, 0).unwrap();
        let first = reader.load(entries[0].0, GuestPc(0x20004)).unwrap().unwrap();
        assert_eq!(first.guest_pc, GuestPc(0x20004));
        // 第二入口已随第一份只读记录装入;删文件后仍可用,不再做 FD 往返。
        fs::remove_file(root.join(entries[0].0.page.name())).unwrap();
        let second = reader.load(entries[1].0, GuestPc(0x30020)).unwrap().unwrap();
        assert_eq!(second.source_words, entries[1].1.source_words);
        let wrong = DiskKey { block: CacheKey { source: entries[1].0.block.source ^ 1,
            ..entries[1].0.block }, ..entries[1].0 };
        assert!(reader.load(wrong, GuestPc(0x30020)).unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn negative_page_memos_are_bounded_and_evict_the_oldest_lookup() {
        let mut resident = Resident::default();
        let first = CacheKey { source: 0, translator: 1, configuration: 2, page_offset: 0 };
        for source in 0..4097 { assert!(resident.claim(CacheKey { source, ..first })); }
        assert_eq!(resident.pages.len(), 4096);
        assert!(resident.bytes <= 64 << 20);
        assert!(!resident.pages.contains_key(&first));
    }
}

impl CacheKey {
    #[cfg(target_os = "android")]
    fn reference(self) -> crate::CacheReference {
        crate::CacheReference {
            translator: format!("{:032x}", self.translator),
            configuration: format!("{:032x}", self.configuration),
            source: format!("{:032x}", self.source),
            page_offset: self.page_offset,
        }
    }
    pub fn new(source: &[u8], translator: u128, configuration: u128, pc: GuestPc) -> Self {
        Self {
            source: xxhash_rust::xxh3::xxh3_128(source),
            translator,
            configuration,
            page_offset: (pc.0 & 4095) as u16,
        }
    }
    fn name(self) -> String {
        format!(
            "{:032x}-{:032x}-{:032x}-{:03x}.a64",
            self.translator, self.configuration, self.source, self.page_offset
        )
    }
}

#[repr(C)]
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable)]
struct Header {
    magic: [u8; 8],
    version: U32<LittleEndian>,
    reserved: U32<LittleEndian>,
    raw_bytes: U64<LittleEndian>,
    packed_bytes: U64<LittleEndian>,
    key_hash: [u8; 32],
    payload_hash: [u8; 32],
    header_hash: [u8; 32],
}

const _: () = assert!(core::mem::size_of::<Header>() == 128);

#[derive(Serialize, Deserialize)]
struct Record {
    key: CacheKey,
    entries: Vec<(CacheKey, Emission)>,
}

#[derive(Debug, thiserror::Error)]
pub enum CacheError {
    #[error("磁盘缓存 I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("磁盘缓存编码: {0}")]
    Codec(String),
}

pub struct DiskCache {
    #[cfg(feature = "probe")]
    root: PathBuf,
    #[cfg(feature = "probe")]
    budget: u64,
    #[cfg(target_os = "android")]
    host: Option<std::sync::Arc<dyn crate::CacheHost>>,
    minimum_words: usize,
    resident: Mutex<Resident>,
}

impl DiskCache {
    #[cfg(feature = "probe")]
    pub fn new(root: PathBuf, budget: u64, minimum_words: usize) -> Result<Self, CacheError> {
        fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            budget,
            minimum_words,
            resident: Mutex::new(Resident::default()),
            #[cfg(target_os = "android")]
            host: None,
        })
    }

    #[cfg(target_os = "android")]
    pub fn hosted(host: std::sync::Arc<dyn crate::CacheHost>, minimum_words: usize) -> Self {
        Self {
            host: Some(host), minimum_words,
            resident: Mutex::new(Resident::default()),
            #[cfg(feature = "probe")]
            root: PathBuf::new(),
            #[cfg(feature = "probe")]
            budget: 0,
        }
    }

    pub fn load(&self, key: impl Into<DiskKey>, pc: GuestPc) -> Result<Option<Emission>, CacheError> {
        let key = key.into();
        let claim = self.resident.lock().expect("页面缓存登记表损坏").claim(key.page);
        if !claim { return Ok(self.resident.lock().expect("页面缓存登记表损坏").selected(key, pc)); }
        // 不持登记锁跨 Binder/磁盘;其他执行线程可以直接翻译尚未装入的块。
        if let Some(entries) = self.read_page(key.page)? {
            self.resident.lock().expect("页面缓存登记表损坏")
                .merge(key.page, entries.into_iter().map(|(key, emission)| (key, Arc::new(emission))), false);
        }
        Ok(self.resident.lock().expect("页面缓存登记表损坏").selected(key, pc))
    }

    fn read_page(&self, key: CacheKey) -> Result<Option<Vec<(CacheKey, Emission)>>, CacheError> {
        #[cfg(target_os = "android")]
        if let Some(host) = &self.host {
            let Some(file) = crate::runtime::sys::cache_file(host.open_cache_read(key.reference()))? else {
                return Ok(None);
            };
            let mut bytes = Vec::new();
            file.take(MAX_PACKED + 129).read_to_end(&mut bytes)?;
            return self.decode_page(key, &bytes);
        }
        #[cfg(feature = "probe")]
        {
            let file = match File::open(self.root.join(key.name())) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let mut bytes = Vec::new();
            file.take(MAX_PACKED + 129).read_to_end(&mut bytes)?;
            return self.decode_page(key, &bytes);
        }
        #[cfg(not(feature = "probe"))]
        Ok(None)
    }

    #[cfg(test)]
    fn decode(&self, key: CacheKey, pc: GuestPc, bytes: &[u8]) -> Result<Option<Emission>, CacheError> {
        let Some(entries) = self.decode_page(DiskKey::from(key).page, bytes)? else { return Ok(None); };
        Ok(entries.into_iter().find(|(saved, _)| *saved == key).map(|(_, mut emission)| {
            emission.rebase(pc); emission
        }))
    }
    fn decode_page(&self, key: CacheKey, bytes: &[u8]) -> Result<Option<Vec<(CacheKey, Emission)>>, CacheError> {
        if bytes.len() < 128 || bytes.len() as u64 > MAX_PACKED + 128 {
            return Ok(None);
        }
        let Ok(header) = Header::read_from_bytes(&bytes[..128]) else {
            return Ok(None);
        };
        if header.magic != MAGIC
            || header.version.get() != FORMAT
            || header.reserved.get() != 0
            || header.raw_bytes.get() > MAX_RAW
            || header.key_hash != <[u8; 32]>::from(Sha256::digest(key.name().as_bytes()))
            || header.header_hash != <[u8; 32]>::from(Sha256::digest(&bytes[..96]))
            || header.packed_bytes.get() != (bytes.len() - 128) as u64
            || header.payload_hash != <[u8; 32]>::from(Sha256::digest(&bytes[128..]))
        {
            return Ok(None);
        }
        let Ok(raw_size) = usize::try_from(header.raw_bytes.get()) else {
            return Ok(None);
        };
        let Ok(raw) = lz4_flex::block::decompress(&bytes[128..], raw_size) else {
            return Ok(None);
        };
        let Ok(record) = postcard::from_bytes::<Record>(&raw) else {
            return Ok(None);
        };
        if record.key != key || record.entries.len() > 1024 {
            return Ok(None);
        }
        let mut offsets = std::collections::BTreeSet::new();
        for (entry, emission) in &record.entries {
            if entry.translator != key.translator || entry.configuration != key.configuration
                || entry.page_offset > 4095 || entry.page_offset & 3 != 0
                || !offsets.insert(entry.page_offset)
                || emission.guest_pc.0 != u64::from(entry.page_offset)
                || emission.validate().is_err() { return Ok(None); }
        }
        Ok(Some(record.entries))
    }

    #[cfg(test)]
    fn encode_record(&self, key: CacheKey, emission: &Emission) -> Result<Option<(Header, Vec<u8>)>, CacheError> {
        self.encode_page(DiskKey::from(key).page, &[(key, Arc::new(emission.clone()))])
    }
    fn encode_page(&self, key: CacheKey, entries: &[(CacheKey, Arc<Emission>)]) -> Result<Option<(Header, Vec<u8>)>, CacheError> {
            let mut portable = Vec::new();
            for (entry, emission) in entries {
            emission
                .validate()
                .map_err(|error| CacheError::Codec(error.into()))?;
            let mut emission = (**emission).clone();
            emission.rebase(GuestPc(u64::from(entry.page_offset)));
            portable.push((*entry, emission));
            }
            let raw = postcard::to_stdvec(&Record {
                key,
                entries: portable,
            })
            .map_err(|error| CacheError::Codec(error.to_string()))?;
            if raw.len() as u64 > MAX_RAW { return Ok(None); }
            let packed = lz4_flex::block::compress(&raw);
            if packed.len() as u64 > MAX_PACKED { return Ok(None); }
            let mut header = Header {
                magic: MAGIC,
                version: U32::new(FORMAT),
                reserved: U32::new(0),
                raw_bytes: U64::new(raw.len() as u64),
                packed_bytes: U64::new(packed.len() as u64),
                key_hash: Sha256::digest(key.name().as_bytes()).into(),
                payload_hash: Sha256::digest(&packed).into(),
                header_hash: [0; 32],
            };
            header.header_hash =
                Sha256::digest(&header.as_bytes()[..96]).into();
        Ok(Some((header, packed)))
    }

    /// 运行时在翻译慢路径外批量调用。每条记录原子替换,末尾同步目录。
    pub fn store_batch<'a>(
        &self,
        entries: impl IntoIterator<Item = (DiskKey, &'a Arc<Emission>)>,
    ) -> Result<usize, CacheError> {
        let mut stored = 0;
        let mut batches: BTreeMap<CacheKey, Vec<(CacheKey, Arc<Emission>)>> = BTreeMap::new();
        for (key, emission) in entries {
            if emission.code.len() >= self.minimum_words {
                batches.entry(key.page).or_default().push((key.block, Arc::clone(emission)));
            }
        }
        for (key, entries) in batches {
            let snapshot = {
                let mut resident = self.resident.lock().expect("页面缓存登记表损坏");
                if !resident.merge(key, entries.iter().cloned(), true) { continue; }
                // 大页超过本地预算时仍允许本次可丢弃的 FD 上传。
                resident.pages.get(&key).map(|page| page.entries.values().cloned().collect::<Vec<_>>()).unwrap_or(entries)
            };
            let Some((header, packed)) = self.encode_page(key, &snapshot)? else { continue; };
            #[cfg(target_os = "android")]
            if let Some(host) = &self.host {
                if crate::runtime::sys::write_cache_record(host.open_cache_write(key.reference()), &[header.as_bytes(), &packed])? {
                    stored += 1;
                }
                continue;
            }
            #[cfg(feature = "probe")]
            {
            let id = TEMPORARY_ID.fetch_add(1, Ordering::Relaxed);
            let temporary = self
                .root
                .join(format!(".{}.{}.tmp", std::process::id(), id));
            let result = (|| -> std::io::Result<()> {
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temporary)?;
                file.write_all(header.as_bytes())?;
                file.write_all(&packed)?;
                file.sync_all()?;
                fs::rename(&temporary, self.root.join(key.name()))?;
                Ok(())
            })();
            if let Err(error) = result {
                let _ = fs::remove_file(&temporary);
                return Err(error.into());
            }
            stored += 1;
            }
        }
        #[cfg(feature = "probe")]
        if stored != 0 && !self.root.as_os_str().is_empty() {
            File::open(&self.root)?.sync_all()?;
            self.trim()?;
        }
        Ok(stored)
    }

    #[cfg(feature = "probe")]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[cfg(feature = "probe")]
    fn trim(&self) -> Result<(), CacheError> {
        let mut files = Vec::new();
        let mut total = 0u64;
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry
                .path()
                .extension()
                .is_none_or(|extension| extension != "a64")
            {
                continue;
            }
            let metadata = entry.metadata()?;
            total = total.saturating_add(metadata.len());
            files.push((
                metadata.accessed().or_else(|_| metadata.modified())?,
                metadata.len(),
                entry.path(),
            ));
        }
        if total <= self.budget {
            return Ok(());
        }
        files.sort_by_key(|item| item.0);
        let target = self.budget.saturating_mul(4) / 5;
        for (_, size, path) in files {
            if total <= target {
                break;
            }
            match fs::remove_file(path) {
                Ok(()) => total = total.saturating_sub(size),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

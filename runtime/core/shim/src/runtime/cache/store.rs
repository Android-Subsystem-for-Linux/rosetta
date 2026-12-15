//! 两代 Bitcask 追加存储：数据文件、定长索引文件、进程内键表与代际轮换。
#![forbid(unsafe_code)]

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
};

pub(super) const MAX_PACKAGE: usize = 1 << 20;
/// 包头：魔数、负载长度、键。负载是带 XXH3-128 校验与编码标记的信封。
pub(super) const HEADER_BYTES: usize = 24;
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"SHC2");
/// 索引项：键、包偏移、负载长度、保留。
pub(super) const ENTRY_BYTES: usize = 32;

/// 两代合计的上限；每代各占一半。瘦身与压缩后单包均长约 450 B，半代 262,144 包约占
/// 118 MiB，与 128 MiB 半代字节上限匹配；满载时进程内键表上限约 20 MiB（每项约 40 B）。
#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) struct Budget {
    pub bytes: u64,
    pub packages: usize,
}

impl Budget {
    pub(in crate::runtime) const DEFAULT: Self = Self {
        bytes: 256 << 20,
        packages: 1 << 19,
    };
}

#[derive(Clone, Copy)]
struct Location {
    offset: u64,
    len: u32,
}

pub(super) struct Generation {
    number: u64,
    data: File,
    index: File,
    keys: HashMap<u128, Location>,
    /// 已读入键表的索引字节数，总是 ENTRY_BYTES 的倍数。
    scanned: u64,
}

impl Generation {
    pub(super) fn path(directory: &Path, number: u64, suffix: &str) -> PathBuf {
        directory.join(format!("{number:016}.{suffix}"))
    }

    fn open(directory: &Path, number: u64) -> io::Result<Self> {
        let open = |suffix| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(Self::path(directory, number, suffix))
        };
        // 索引先于数据创建：只有数据没有索引的一代是删到一半的残留，见 Store::open。
        let index = open("index")?;
        let data = open("data")?;
        let mut generation = Self {
            number,
            data,
            index,
            keys: HashMap::new(),
            scanned: 0,
        };
        generation.refresh()?;
        Ok(generation)
    }

    fn remove(directory: &Path, number: u64) -> io::Result<()> {
        for suffix in ["index", "data"] {
            match fs::remove_file(Self::path(directory, number, suffix)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }

    /// 读入其他进程追加的索引项；不完整的尾项是写到一半的追加，留给下一个写者截断。
    fn refresh(&mut self) -> io::Result<()> {
        let size = self.index.metadata()?.len();
        let end = size - size % ENTRY_BYTES as u64;
        if end <= self.scanned {
            return Ok(());
        }
        let mut bytes = vec![0; (end - self.scanned) as usize];
        self.index.read_exact_at(&mut bytes, self.scanned)?;
        for entry in bytes.as_chunks::<ENTRY_BYTES>().0 {
            let key = u128::from_le_bytes(entry[0..16].try_into().expect("key field"));
            let offset = u64::from_le_bytes(entry[16..24].try_into().expect("offset field"));
            let len = u32::from_le_bytes(entry[24..28].try_into().expect("length field"));
            self.keys.insert(key, Location { offset, len });
        }
        self.scanned = end;
        Ok(())
    }

    fn unlinked(&self) -> io::Result<bool> {
        Ok(self.index.metadata()?.nlink() == 0)
    }

    /// 读取并核对包头；任何不一致都按未命中处理。
    fn read(&self, key: u128, location: Location) -> Option<Vec<u8>> {
        let len = location.len as usize;
        if len > MAX_PACKAGE {
            return None;
        }
        let mut bytes = vec![0; HEADER_BYTES + len];
        self.data.read_exact_at(&mut bytes, location.offset).ok()?;
        let (header, payload) = bytes.split_at(HEADER_BYTES);
        let magic = u32::from_le_bytes(header[0..4].try_into().expect("magic field"));
        let stored_len = u32::from_le_bytes(header[4..8].try_into().expect("length field"));
        let stored_key = u128::from_le_bytes(header[8..24].try_into().expect("key field"));
        (magic == RECORD_MAGIC && stored_len == location.len && stored_key == key)
            .then(|| payload.to_vec())
    }

    /// 调用方持目录锁且刚 refresh 过，`scanned` 就是索引的完整长度。
    fn append(&mut self, key: u128, payload: &[u8]) -> io::Result<()> {
        let len =
            u32::try_from(payload.len()).map_err(|_| io::Error::other("package too large"))?;
        let offset = self.data.metadata()?.len().next_multiple_of(8);
        let mut record = Vec::with_capacity(HEADER_BYTES + payload.len());
        record.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
        record.extend_from_slice(&len.to_le_bytes());
        record.extend_from_slice(&key.to_le_bytes());
        record.extend_from_slice(payload);
        self.data.write_all_at(&record, offset)?;
        // 写者在追加索引项前崩溃留下的半项。
        if self.index.metadata()?.len() != self.scanned {
            self.index.set_len(self.scanned)?;
        }
        let mut entry = [0; ENTRY_BYTES];
        entry[0..16].copy_from_slice(&key.to_le_bytes());
        entry[16..24].copy_from_slice(&offset.to_le_bytes());
        entry[24..28].copy_from_slice(&len.to_le_bytes());
        self.index.write_all_at(&entry, self.scanned)?;
        self.scanned += ENTRY_BYTES as u64;
        self.keys.insert(key, Location { offset, len });
        Ok(())
    }
}

/// 一组编译条件的当前代与上一代。
pub(super) struct Store {
    directory: PathBuf,
    current: Generation,
    previous: Option<Generation>,
}

impl Store {
    pub(super) fn open(directory: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&directory)?;
        let mut numbers = Vec::new();
        let mut data = Vec::new();
        for entry in fs::read_dir(&directory)? {
            let name = entry?.file_name();
            let Some((number, suffix)) = name.to_str().and_then(|name| name.split_once('.')) else {
                continue;
            };
            match (number.parse::<u64>(), suffix) {
                (Ok(number), "index") => numbers.push(number),
                (Ok(number), "data") => data.push(number),
                _ => {}
            }
        }
        numbers.sort_unstable();
        // 只有最新的两代有效；更早的是轮换时没删完的残留，打开着它们的读者不受删除影响。
        // 并发轮换中的新一代号码更大，不会被当成残留。
        let live = numbers.split_off(numbers.len().saturating_sub(2));
        let oldest = live.first().copied().unwrap_or(1);
        for number in numbers
            .into_iter()
            .chain(data)
            .filter(|&number| number < oldest)
        {
            Generation::remove(&directory, number)?;
        }
        let current = Generation::open(&directory, live.last().copied().unwrap_or(1))?;
        let previous = match live.len() {
            2 => Some(Generation::open(&directory, live[0])?),
            _ => None,
        };
        Ok(Self {
            directory,
            current,
            previous,
        })
    }

    pub(super) fn open_lock(directory: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("lock"))
    }

    pub(super) fn refresh(&mut self) -> io::Result<()> {
        // 轮换总会先创建下一代；平台清掉缓存目录时当前代已无名字。
        let rotated = self.current.unlinked()?
            || Generation::path(&self.directory, self.current.number + 1, "index").exists();
        if rotated {
            *self = Self::open(self.directory.clone())?;
            return Ok(());
        }
        self.current.refresh()?;
        if let Some(previous) = &mut self.previous {
            previous.refresh()?;
        }
        Ok(())
    }

    /// 返回负载与它是否在上一代。
    pub(super) fn find(&mut self, key: u128) -> Option<(Vec<u8>, bool)> {
        for (generation, old) in std::iter::once((&mut self.current, false))
            .chain(self.previous.as_mut().map(|it| (it, true)))
        {
            if let Some(&location) = generation.keys.get(&key) {
                let payload = generation.read(key, location);
                if payload.is_none() {
                    generation.keys.remove(&key);
                }
                return payload.map(|payload| (payload, old));
            }
        }
        None
    }

    /// 调用方持目录锁；整批仅 refresh 一次，逐条写入并按需轮换。
    pub(super) fn append_batch(
        &mut self,
        batch: &[(u128, Vec<u8>)],
        budget: Budget,
    ) -> io::Result<()> {
        self.refresh()?;
        for (key, payload) in batch {
            if self.current.keys.contains_key(key) {
                continue;
            }
            let bytes = self.current.data.metadata()?.len() + (HEADER_BYTES + payload.len()) as u64;
            if bytes > budget.bytes / 2 || self.current.keys.len() >= budget.packages / 2 {
                let next = Generation::open(&self.directory, self.current.number + 1)?;
                if let Some(old) = self.previous.take() {
                    Generation::remove(&self.directory, old.number)?;
                }
                self.previous = Some(std::mem::replace(&mut self.current, next));
            }
            self.current.append(*key, payload)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.current.keys.len() + self.previous.as_ref().map_or(0, |it| it.keys.len())
    }
}

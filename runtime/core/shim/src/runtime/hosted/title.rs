//! 本进程的 Linux 显示名。executor 的 AMS 组件名不变，ps 看到的名字由
//! 线程组 leader 的 comm 与原始 argv 字符串决定，两者都在本进程内。

use std::{fs, io};

/// Linux `TASK_COMM_LEN` 计入结尾的 NUL。
pub(crate) const COMM_LIMIT: usize = 15;

/// `arg_start` 与 `arg_end` 是从 stat 第 3 个字段数起的下标。
const ARG_START: usize = 45;
const ARG_END: usize = 46;

/// 改线程组 leader 的 comm 与原始 argv 区。超过内核 comm 上限的名称被截断；
/// argv 区装不下时报告实际需要与可用字节数，不写半截名称。
pub(crate) fn set(name: &[u8]) -> io::Result<()> {
    let name = truncate(name);
    write_comm(name)?;
    write_argv(name)
}

fn truncate(name: &[u8]) -> &[u8] {
    let end = name
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(name.len());
    &name[..end.min(COMM_LIMIT)]
}

/// 目标是 leader 的 comm：`prctl(PR_SET_NAME)` 只会改调用线程，而 Binder 事务
/// 跑在进程 Binder 线程池上，ps 报告的却是 leader。
fn write_comm(name: &[u8]) -> io::Result<()> {
    let path = format!("/proc/self/task/{}/comm", std::process::id());
    fs::write(&path, name).map_err(|error| io::Error::new(error.kind(), format!("{path}: {error}")))
}

fn write_argv(name: &[u8]) -> io::Result<()> {
    let (start, capacity) = argv_area()?;
    if name.len() >= capacity as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "argv area at {start} holds {capacity} bytes, {:?} needs {}",
                String::from_utf8_lossy(name),
                name.len() + 1
            ),
        ));
    }
    // SAFETY: `start .. start + capacity` 是本进程原始的 argv 字符串区，随栈映射
    // 一直可写，且不与任何 Rust 引用或其他分配重叠；写入长度已在上面校对。
    unsafe {
        std::ptr::write_bytes(start as *mut u8, 0, capacity as usize);
        std::ptr::copy_nonoverlapping(name.as_ptr(), start as *mut u8, name.len());
    }
    Ok(())
}

/// 读原始 argv 字符串区的边界。第 2 个字段是带括号的 comm，自身可能含空格、
/// ')' 或非 UTF-8 字节，所以整个 stat 按字节切分，数字字段从最后一个 ')' 之后开始。
fn argv_area() -> io::Result<(u64, u64)> {
    let stat = fs::read("/proc/self/stat")?;
    let tail = stat
        .iter()
        .rposition(|byte| *byte == b')')
        .map_or(&[][..], |end| &stat[end + 1..]);
    let fields: Vec<&[u8]> = tail
        .split(u8::is_ascii_whitespace)
        .filter(|field| !field.is_empty())
        .collect();
    if fields.len() <= ARG_END {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("/proc/self/stat has {} numeric fields", fields.len()),
        ));
    }
    let parse = |index: usize, field: &str| -> io::Result<u64> {
        let raw = std::str::from_utf8(fields[index]).map_err(|error| {
            io::Error::new(io::ErrorKind::InvalidData, format!("{field}: {error}"))
        })?;
        raw.parse().map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{field} {raw:?}: {error}"),
            )
        })
    };
    let start = parse(ARG_START, "arg_start")?;
    let end = parse(ARG_END, "arg_end")?;
    if start == 0 || end <= start {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("argv area {start}..{end}"),
        ));
    }
    Ok((start, end - start))
}

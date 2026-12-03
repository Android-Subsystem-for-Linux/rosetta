use super::*;
use std::collections::BTreeMap;

impl Fixture {
    pub fn descriptors() -> BTreeMap<i32, std::path::PathBuf> {
        // 先关闭枚举目录，再观察各 FD，排除枚举本身的临时描述符。
        let numbers: Vec<_> = std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .map(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_str()
                    .unwrap()
                    .parse::<i32>()
                    .unwrap()
            })
            .collect();
        numbers
            .into_iter()
            .filter_map(
                |fd| match std::fs::read_link(format!("/proc/self/fd/{fd}")) {
                    Ok(target) => Some((fd, target)),
                    Err(error) => {
                        assert_eq!(error.raw_os_error(), Some(libc::ENOENT));
                        None
                    }
                },
            )
            .collect()
    }

    /// 观察内核 FD/flags，而不给 Wake 增加测试专用的 RawFd 接口。
    pub fn local_reader(before: &BTreeMap<i32, std::path::PathBuf>) -> i32 {
        let current = Self::descriptors();
        let created: Vec<_> = current
            .iter()
            .filter(|(fd, _)| !before.contains_key(*fd))
            .collect();
        assert_eq!(
            created.len(),
            2,
            "one local socketpair owns exactly two FDs"
        );
        let mut readers = Vec::new();
        for (&fd, target) in created {
            assert!(target.to_string_lossy().starts_with("socket:["));
            assert_ne!(
                unsafe { libc::fcntl(fd, libc::F_GETFD) } & libc::FD_CLOEXEC,
                0
            );
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            assert!(flags >= 0);
            assert_ne!(flags & libc::O_NONBLOCK, 0);
            if flags & libc::O_ASYNC != 0 {
                readers.push(fd);
            }
        }
        assert_eq!(readers.len(), 1, "only the actual receiver arms FASYNC");
        readers[0]
    }
}

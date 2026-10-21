use super::*;
use std::{fs::File, os::fd::AsFd};

mod anonymous;
mod files;
mod parameters;

struct Fixture;

impl Fixture {
    fn page_size() -> usize {
        usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap()
    }

    fn reservation(pages: usize) -> Reservation {
        Reservation::new(pages * Self::page_size()).unwrap()
    }

    fn anonymous(reservation: &mut Reservation, offset: usize, length: usize) {
        Self::must_succeed(unsafe {
            reservation.replace(
                offset,
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                None,
                0,
            )
        });
    }

    fn must_succeed<T, E>(result: Result<T, E>) -> T {
        match result {
            Ok(value) => value,
            Err(_) => {
                // 意外原生失败可能留下空洞；不能 panic 展开后无条件 Drop。
                let message = b"unexpected fixed mapping failure\n";
                unsafe {
                    libc::write(2, message.as_ptr().cast(), message.len());
                    libc::_exit(96)
                }
            }
        }
    }

    fn file(pages: usize) -> File {
        let file =
            rustix::fs::memfd_create(c"shim-reservation-test", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap();
        rustix::fs::ftruncate(&file, (Self::page_size() * pages) as u64).unwrap();
        file.into()
    }

    fn read(base: u64, offset: usize) -> u8 {
        // 调用点仅在成功的可读映射范围内读取；不产生跨映射更新的 Rust 引用。
        unsafe { std::ptr::read_volatile((base as usize + offset) as *const u8) }
    }

    fn write(base: u64, offset: usize, value: u8) {
        // 调用点仅在成功的可写映射范围内写入。
        unsafe { std::ptr::write_volatile((base as usize + offset) as *mut u8, value) }
    }

    fn errno<T, E: Into<io::Error>>(result: Result<T, E>, expected: i32) {
        assert_eq!(result.err().unwrap().into().raw_os_error(), Some(expected));
    }

    fn permissions(address: u64) -> Option<String> {
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        maps.lines().find_map(|line| {
            let mut fields = line.split_whitespace();
            let (begin, end) = fields.next().unwrap().split_once('-').unwrap();
            let begin = u64::from_str_radix(begin, 16).unwrap();
            let end = u64::from_str_radix(end, 16).unwrap();
            let permissions = fields.next().unwrap();
            (begin <= address && address < end).then(|| permissions.to_owned())
        })
    }

    fn guarded(reservation: &Reservation) {
        let page = reservation.page_size() as u64;
        for address in [
            reservation.base() - page,
            reservation.base() + reservation.capacity() as u64,
        ] {
            assert_eq!(Self::permissions(address).as_deref(), Some("---p"));
        }
    }
}

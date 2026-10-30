//! poll/select 与 A64 ppoll/pselect6 之间的超时描述转换。
use super::{Result, call, copy_from_user, copy_to_user, error_number};

pub(super) fn poll(arguments: [u64; 6]) -> Result {
    let duration = milliseconds(arguments[2] as i32)?;
    let address = duration
        .as_ref()
        .map_or(0, |value| value as *const _ as u64);
    call(
        libc::SYS_ppoll,
        [arguments[0], arguments[1], address, 0, 0, 0],
    )
}

pub(super) fn epoll_wait(arguments: [u64; 6]) -> Result {
    let duration = milliseconds(arguments[3] as i32)?;
    let address = duration
        .as_ref()
        .map_or(0, |value| value as *const _ as u64);
    epoll_events(arguments, address, 0, 0)
}

pub(super) fn epoll_pwait(arguments: [u64; 6]) -> Result {
    epoll_events(arguments, arguments[3], arguments[4], arguments[5])
}

pub(super) fn epoll_ctl(arguments: [u64; 6]) -> Result {
    let address = arguments[3];
    let event = if address == 0 {
        None
    } else {
        let mut bytes = [0; 12];
        copy_from_user(address, &mut bytes)?;
        Some([
            u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as u64,
            u64::from_ne_bytes(bytes[4..].try_into().unwrap()),
        ])
    };
    let address = event.as_ref().map_or(0, |value| value.as_ptr() as u64);
    call(
        libc::SYS_epoll_ctl,
        [arguments[0], arguments[1], arguments[2], address, 0, 0],
    )
}

fn epoll_events(arguments: [u64; 6], timeout: u64, mask: u64, mask_size: u64) -> Result {
    if arguments[2] == 0 || arguments[2] > i32::MAX as u64 {
        return Err(error_number(libc::EINVAL));
    }
    let capacity = arguments[2] as usize;
    let mut native = Vec::new();
    native
        .try_reserve_exact(capacity)
        .map_err(|_| error_number(libc::ENOMEM))?;
    native.resize(capacity, [0u64; 2]);
    let result = call(
        libc::SYS_epoll_pwait,
        [
            arguments[0],
            native.as_mut_ptr() as u64,
            arguments[2],
            timeout,
            mask,
            mask_size,
        ],
    )?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(result as usize * 12)
        .map_err(|_| error_number(libc::ENOMEM))?;
    for [events, data] in native.into_iter().take(result as usize) {
        output.extend_from_slice(&(events as u32).to_ne_bytes());
        output.extend_from_slice(&data.to_ne_bytes());
    }
    copy_to_user(arguments[1], &output)?;
    Ok(result)
}

fn milliseconds(timeout: i32) -> core::result::Result<Option<libc::timespec>, i64> {
    if timeout == -1 {
        Ok(None)
    } else if timeout >= 0 {
        Ok(Some(libc::timespec {
            tv_sec: i64::from(timeout / 1000),
            tv_nsec: i64::from(timeout % 1000) * 1_000_000,
        }))
    } else {
        Err(error_number(libc::EINVAL))
    }
}

pub(super) fn select(arguments: [u64; 6]) -> Result {
    let address = arguments[4];
    let mut duration = if address == 0 {
        None
    } else {
        let mut bytes = [0; 16];
        copy_from_user(address, &mut bytes)?;
        let seconds = i64::from_ne_bytes(bytes[..8].try_into().unwrap());
        let micros = i64::from_ne_bytes(bytes[8..].try_into().unwrap());
        if seconds < 0 || !(0..1_000_000).contains(&micros) {
            return Err(error_number(libc::EINVAL));
        }
        Some(libc::timespec {
            tv_sec: seconds,
            tv_nsec: micros * 1000,
        })
    };
    let timeout = duration.as_mut().map_or(0, |value| value as *mut _ as u64);
    let result = call(
        libc::SYS_pselect6,
        [
            arguments[0],
            arguments[1],
            arguments[2],
            arguments[3],
            timeout,
            0,
        ],
    );
    if let Some(duration) = duration {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&duration.tv_sec.to_ne_bytes());
        bytes[8..].copy_from_slice(&(duration.tv_nsec / 1000).to_ne_bytes());
        copy_to_user(address, &bytes)?;
    }
    result
}

pub(super) fn epoll_create(size: u64) -> Result {
    if size == 0 || size > i32::MAX as u64 {
        return Err(error_number(libc::EINVAL));
    }
    call(libc::SYS_epoll_create1, [0, 0, 0, 0, 0, 0])
}

pub(super) fn eventfd(initial: u64) -> Result {
    call(libc::SYS_eventfd2, [initial, 0, 0, 0, 0, 0])
}

pub(super) fn signalfd(arguments: [u64; 6]) -> Result {
    call(
        libc::SYS_signalfd4,
        [arguments[0], arguments[1], arguments[2], 0, 0, 0],
    )
}

pub(super) fn inotify_init() -> Result {
    call(libc::SYS_inotify_init1, [0, 0, 0, 0, 0, 0])
}

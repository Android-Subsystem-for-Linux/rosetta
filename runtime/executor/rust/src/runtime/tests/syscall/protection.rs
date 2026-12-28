//! 服务必须拒绝破坏自己的协议页，正常回复 errno 后仍能继续握手。
use super::*;

mod dispatch;
mod request;
mod snapshot;

use dispatch::Service;
use request::Request;
use snapshot::Snapshot;

const GUARD: u64 = 2 * ALIGN;
const GUEST: u64 = 4 * ALIGN;
const GUARD_BYTE: u8 = 0x71;
const GUEST_BYTE: u8 = 0xc3;

#[test]
fn self_destructive_requests_reply_ebusy_and_keep_the_service_alive() {
    if Fixture::child(
        "protection::self_destructive_requests_reply_ebusy_and_keep_the_service_alive",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    fixture.map(
        GUARD,
        libc::PROT_READ | libc::PROT_WRITE,
        libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
        0,
    );
    let guard = fixture.space.host_address(GUARD, ALIGN).unwrap();
    unsafe { (guard as *mut u8).write_bytes(GUARD_BYTE, ALIGN as usize) };
    {
        let message = fixture.message().unwrap(); // 真实构造成功后，两协议页已固定。
        let peer = fixture.peer;
        let stop = RunControl::default();
        let requests = Request::destructive();
        let count = requests.len();
        Snapshot::take(&fixture.space);
        let counts = thread::scope(|scope| {
            let space = &mut fixture.space;
            let message_ref = &message;
            let stop_ref = &stop;
            let worker = scope.spawn(move || {
                let mut service = Service::new(space);
                // 唯一服务线程独占 AS；对端只经既有 Peer RW 别名发布 payload。
                unsafe { message_ref.serve(stop_ref, |number, args| service.call(number, args)) }
                    .unwrap();
                service.counts()
            });
            for request in requests {
                request.expect(peer, -i64::from(libc::EBUSY));
                Request::guest_map().expect(peer, GUEST as i64);
                Request::benign().expect(peer, i64::from(std::process::id()));
            }
            stop.request_stop().unwrap();
            while !worker.is_finished() {
                message.wake_for_shutdown().unwrap();
                thread::yield_now();
            }
            worker.join().unwrap()
        });
        assert_eq!(counts, (count, count, count));
        assert_eq!(peer.req_seq().load(Ordering::Acquire), (3 * count) as u32);
        assert_eq!(
            peer.result().load(Ordering::Acquire),
            u64::from(std::process::id())
        );
        // 所有原生写者已经 join，才在测试线程完整读取页与真实权限。
        Snapshot::take(&fixture.space);
        assert_eq!(unsafe { (guard as *const u8).read_volatile() }, GUARD_BYTE);
        let guest = fixture.space.host_address(GUEST, ALIGN).unwrap();
        let bytes = unsafe { (guest as *const [u8; PAGE as usize]).read_volatile() };
        assert!(bytes.iter().all(|byte| *byte == GUEST_BYTE));
    }
    drop(fixture); // Message、服务与关闭调用全部结束后才析构唯一 AS。
    Fixture::complete();
}

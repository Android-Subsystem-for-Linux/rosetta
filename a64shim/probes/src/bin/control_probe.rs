//! 专用 socketpair 互操作输入。只在 Android arm64 执行,不属于 baseline。
#[cfg(target_os = "android")]
type CacheEntry = (u32, String, String, u32, u64, u64);
type LoadReply = (
    Vec<(u8, u32)>,
    Vec<CacheEntry>,
    Vec<zbus::zvariant::OwnedFd>,
);

fn main() {
    use a64shim::runtime::{control, sys};
    use std::io::{BufRead, Write};
    let fd: i32 = std::env::args()
        .nth(1)
        .expect("控制 FD")
        .parse()
        .expect("FD 数字");
    let uid: u32 = std::env::args()
        .nth(2)
        .expect("可信创建 UID")
        .parse()
        .expect("UID 数字");
    let mut fds = sys::take_fds(vec![fd]).expect("接管控制 FD");
    let mappings = std::sync::Arc::new(a64shim::runtime::files::Table::default());
    let receiver = std::sync::Arc::clone(&mappings);
    let ledger = std::sync::Arc::new(a64shim::runtime::cache::Ledger::default());
    futures_lite::future::block_on(async {
        let server = control::ControlServer::start(
            fds.pop().unwrap(),
            uid,
            mappings,
            std::sync::Arc::clone(&ledger),
        )
        .await
        .expect("P2P 服务握手");
        CacheProbe::run(server.connection())
            .await
            .expect("Go/Rust cache interoperability");
        a64shim_probes::production::cache_interop(server.connection())
            .await
            .expect("execution cache interoperability");
        if std::env::args().nth(3).as_deref() == Some("performance") {
            a64shim_probes::production::cache_performance(server.connection())
                .expect("cache performance comparison");
            CacheProbe::rpc_costs(server.connection())
                .await
                .expect("cache FD/RPC costs");
        }
        eprintln!(
            "PASS cache native_dbus sealed_payload ranges empty missing first_writer remove snapshot errors introspection"
        );
        let connection = server.connection().clone();
        std::thread::spawn(move || {
            let mut held = None;
            for line in std::io::stdin().lock().lines() {
                let line = line.unwrap();
                if let Some(query) = line.strip_prefix("LEDGER ") {
                    let fields: Vec<_> = query.split_whitespace().collect();
                    let (revision, available, present) =
                        ledger.probe_contains(fields[0], fields[1]);
                    println!("LEDGER {revision} {available} {present}");
                } else if line == "STRESS" {
                    let before = std::fs::read_dir("/proc/self/fd").unwrap().count();
                    for _ in 0..64 {
                        futures_lite::future::block_on(CacheProbe::run(&connection))
                            .expect("cache stress");
                    }
                    let after = std::fs::read_dir("/proc/self/fd").unwrap().count();
                    assert_eq!(before, after, "Rust FD leak");
                    println!("STRESS 64");
                } else if line == "COUNT" {
                    println!("COUNT {}", receiver.count());
                } else if let Some(identity) = line.strip_prefix("HOLD ") {
                    held = Some(receiver.get(identity.parse().unwrap()).unwrap());
                    println!("HELD");
                } else if line == "DROP" {
                    held = None;
                    println!("DROPPED");
                } else if let Some(identity) = line.strip_prefix("WRITE ") {
                    let file = receiver.get(identity.parse().unwrap()).unwrap();
                    let result = rustix::io::pwrite(file.file.as_ref(), b"o", 0)
                        .map(|_| 0)
                        .unwrap_or_else(|error| error.raw_os_error());
                    println!("WRITE {result}");
                } else {
                    let resource = if line == "HELD" {
                        Ok(std::sync::Arc::clone(
                            held.as_ref().expect("held reference"),
                        ))
                    } else {
                        receiver.get(line.parse().expect("映射身份"))
                    };
                    match resource {
                        Ok(resource) => {
                            let mut bytes = [0u8; 64];
                            let count = sys::file_bytes(&resource.file, 0, &mut bytes)
                                .expect("位置读取映射文件");
                            println!("MAPPING 0 {}", String::from_utf8_lossy(&bytes[..count]));
                        }
                        Err(error) => println!("MAPPING {}", error.raw_os_error().unwrap()),
                    }
                }
                std::io::stdout().flush().unwrap();
            }
        });
        println!("READY {} {}", sys::pid(), sys::native_tid());
        std::io::stdout().flush().unwrap();
        server.closed().await;
    });
}

#[cfg(target_os = "android")]
struct CacheProbe;

#[cfg(target_os = "android")]
impl CacheProbe {
    const PATH: &'static str = "/com/github/rosetta/Sentry/Cache";
    const INTERFACE: &'static str = "com.github.rosetta.Cache";

    async fn rpc_costs(connection: &zbus::Connection) -> Result<(), Box<dyn std::error::Error>> {
        use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
        use std::{fs::File, io::Write, os::unix::fs::FileExt, time::Instant};
        let bytes: Vec<u8> = (0..64 * 4096).map(|i| (i & 255) as u8).collect();
        let mut file = File::from(memfd_create(
            c"cache-rpc-cost",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )?);
        file.write_all(&bytes)?;
        fcntl_add_seals(
            &file,
            SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL,
        )?;
        let keys: Vec<_> = (0..64).map(|i| format!("key-{i}")).collect();
        let entries: Vec<_> = keys
            .iter()
            .enumerate()
            .map(|(i, key)| ("rpc-cost", key.as_str(), (i * 4096) as u64, 4096u64))
            .collect();
        connection
            .call_method(
                None::<&str>,
                Self::PATH,
                Some(Self::INTERFACE),
                "Store",
                &(entries, zbus::zvariant::Fd::from(&file)),
            )
            .await?;
        async_io::Timer::after(std::time::Duration::from_millis(100)).await;
        for count in [1usize, 8, 64] {
            for sample in 0..16 {
                let queries: Vec<_> = keys[..count]
                    .iter()
                    .map(|key| ("rpc-cost", key.as_str()))
                    .collect();
                let start = Instant::now();
                let reply = connection
                    .call_method(
                        None::<&str>,
                        Self::PATH,
                        Some(Self::INTERFACE),
                        "Load",
                        &(queries,),
                    )
                    .await?;
                type Reply = (
                    Vec<(u8, u32)>,
                    Vec<(u32, String, String, u32, u64, u64)>,
                    Vec<zbus::zvariant::OwnedFd>,
                );
                let (results, entries, fds) = reply.body().deserialize::<Reply>()?;
                let rpc = start.elapsed().as_nanos();
                assert!(results.iter().all(|r| *r == (0, 1)) && entries.len() == count);
                let files: Vec<File> = fds
                    .into_iter()
                    .map(|fd| File::from(std::os::fd::OwnedFd::from(fd)))
                    .collect();
                // Wait for real persistent files, not only the accepted memfd views.
                assert!(
                    files
                        .iter()
                        .all(|file| rustix::fs::fcntl_get_seals(file).is_err())
                );
                let start = Instant::now();
                let mut data = vec![vec![0u8; 4096]; count];
                for (slot, entry) in data.iter_mut().zip(&entries) {
                    files[entry.3 as usize].read_exact_at(slot, entry.4)?;
                }
                let read = start.elapsed().as_nanos();
                assert!(data.iter().all(|slot| slot == &bytes[..4096]));
                eprintln!(
                    "CACHE_RPC {{\"entries\":{count},\"sample\":{sample},\"rpc_ns\":{rpc},\"read_ns\":{read},\"bytes\":{}}}",
                    count * 4096
                );
            }
        }
        connection
            .call_method(
                None::<&str>,
                Self::PATH,
                Some(Self::INTERFACE),
                "Remove",
                &(keys
                    .iter()
                    .map(|key| ("rpc-cost", key.as_str()))
                    .collect::<Vec<_>>(),),
            )
            .await?;
        Ok(())
    }

    async fn run(connection: &zbus::Connection) -> Result<(), Box<dyn std::error::Error>> {
        use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
        use std::{fs::File, io::Write, os::unix::fs::FileExt};
        let mut file = File::from(memfd_create(
            c"cache-interop",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )?);
        file.write_all(b"firstsecond")?;
        fcntl_add_seals(
            &file,
            SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL,
        )?;
        let entries = vec![
            ("group", "first", 0u64, 5u64),
            ("group", "second", 5, 6),
            ("group", "empty", 0, 0),
        ];
        let reply = connection
            .call_method(
                None::<&str>,
                Self::PATH,
                Some(Self::INTERFACE),
                "Store",
                &(entries, zbus::zvariant::Fd::from(&file)),
            )
            .await?;
        let statuses: Vec<u8> = reply.body().deserialize()?;
        assert_eq!(statuses, [0, 0, 0]);
        let reply = connection
            .call_method(
                None::<&str>,
                Self::PATH,
                Some(Self::INTERFACE),
                "Store",
                &(
                    vec![("group", "first", 5u64, 6u64)],
                    zbus::zvariant::Fd::from(&file),
                ),
            )
            .await?;
        assert_eq!(reply.body().deserialize::<Vec<u8>>()?, [1]);
        // Both invalid range and invalid signature must release received FDs.
        let bad = connection
            .call_method(
                None::<&str>,
                Self::PATH,
                Some(Self::INTERFACE),
                "Store",
                &(
                    vec![("group", "bad", 10u64, 20u64)],
                    zbus::zvariant::Fd::from(&file),
                ),
            )
            .await;
        assert!(bad.is_err());
        let bad = connection
            .call_method(
                None::<&str>,
                Self::PATH,
                Some(Self::INTERFACE),
                "Store",
                &(0u32, zbus::zvariant::Fd::from(&file)),
            )
            .await;
        assert!(bad.is_err());
        drop(file);
        let reply = connection
            .call_method(
                None::<&str>,
                Self::PATH,
                Some(Self::INTERFACE),
                "Load",
                &(vec![
                    ("group", "first"),
                    ("group", "second"),
                    ("group", "empty"),
                    ("group", "missing"),
                ],),
            )
            .await?;
        let (results, entries, fds): LoadReply = reply.body().deserialize()?;
        assert_eq!(results, [(0, 1), (0, 1), (0, 1), (1, 0)]);
        let files: Vec<File> = fds
            .into_iter()
            .map(|fd| File::from(std::os::fd::OwnedFd::from(fd)))
            .collect();
        for (index, _, _, fd, offset, length) in &entries {
            let mut bytes = vec![0u8; *length as usize];
            files[*fd as usize].read_exact_at(&mut bytes, *offset)?;
            assert_eq!(
                bytes,
                match index {
                    0 => b"first".as_slice(),
                    1 => b"second".as_slice(),
                    _ => &[],
                }
            );
        }
        let reply = connection
            .call_method(
                None::<&str>,
                Self::PATH,
                Some(Self::INTERFACE),
                "Remove",
                &(vec![
                    ("group", "first"),
                    ("group", "second"),
                    ("group", "empty"),
                    ("group", "missing"),
                ],),
            )
            .await?;
        assert_eq!(reply.body().deserialize::<Vec<u8>>()?, [0, 0, 0, 1]);
        // Removal must not break the already-received original payload views.
        let mut bytes = [0u8; 5];
        files[entries[0].3 as usize].read_exact_at(&mut bytes, entries[0].4)?;
        assert_eq!(&bytes, b"first");
        drop(files);
        let reply = connection
            .call_method(
                None::<&str>,
                Self::PATH,
                Some(Self::INTERFACE),
                "Ledger",
                &(),
            )
            .await?;
        let (_, available, entries): (u64, bool, Vec<(String, String, u64)>) =
            reply.body().deserialize()?;
        assert!(available && !entries.iter().any(|(group, _, _)| group == "group"));
        let reply = connection
            .call_method(
                None::<&str>,
                Self::PATH,
                Some("org.freedesktop.DBus.Introspectable"),
                "Introspect",
                &(),
            )
            .await?;
        let xml: String = reply.body().deserialize()?;
        assert!(
            xml.contains("a(ussutt)")
                && xml.contains("Store")
                && xml.contains("Ledger")
                && !xml.contains("Fetch")
                && !xml.contains("Publish")
                && !xml.contains("Batch")
        );
        Ok(())
    }
}

#[cfg(not(target_os = "android"))]
fn main() {
    panic!("控制互操作探针只用于 Android arm64");
}

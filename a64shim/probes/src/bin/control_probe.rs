//! 原控制面与共享 SQLite 缓存探针，只在 Android arm64 执行。
#[cfg(target_os = "android")]
fn main() {
    use a64shim::runtime::cache::CacheRuntime;
    use a64shim::runtime::{control, sys};
    use std::io::{BufRead, Write};
    let mode = std::env::args().nth(1).expect("probe mode or control FD");
    if mode == "cache-check" {
        let directory = std::env::args().nth(2).expect("probe dataDir");
        futures_lite::future::block_on(a64shim_probes::production::cache_interop(&directory))
            .expect("cache execution interoperability");
        DatabaseCacheProbe::run(&directory).expect("multi-process database cache");
        return;
    }
    if mode == "cache-publish" || mode == "cache-save" {
        let directory = std::env::args().nth(2).expect("probe dataDir");
        let value = std::env::args().nth(3).expect("publication stage or tag");
        let (group, tag, pause) = if mode == "cache-publish" {
            (format!("interrupted-{value}"), 1, Some(value.as_str()))
        } else {
            (
                "concurrent-probe".into(),
                value.parse().expect("cache tag"),
                None,
            )
        };
        CacheRuntime::probe_store(directory.into(), &group, tag, pause).expect("probe publication");
        return;
    }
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
    futures_lite::future::block_on(async {
        let server = control::ControlServer::start(fds.pop().unwrap(), uid, mappings)
            .await
            .expect("P2P 服务握手");
        let directory = std::env::args().nth(3).expect("cache database dataDir");
        a64shim_probes::production::cache_interop(&directory)
            .await
            .expect("direct cache interoperability");
        DatabaseCacheProbe::run(&directory).expect("multi-process database cache");
        if std::env::args().nth(4).as_deref() == Some("performance") {
            a64shim_probes::production::cache_performance(&directory)
                .expect("cache performance comparison");
        }
        std::thread::spawn(move || {
            let mut held = None;
            let original_limit = rustix::process::getrlimit(rustix::process::Resource::Nofile);
            let mut pressure_files = Vec::new();
            for line in std::io::stdin().lock().lines() {
                let line = line.unwrap();
                if let Some(limit) = line.strip_prefix("LIMIT ") {
                    rustix::process::setrlimit(
                        rustix::process::Resource::Nofile,
                        rustix::process::Rlimit {
                            current: Some(limit.parse().unwrap()),
                            maximum: original_limit.maximum,
                        },
                    )
                    .unwrap();
                    println!("LIMITED");
                } else if let Some(count) = line.strip_prefix("FDS ") {
                    let count: usize = count.parse().unwrap();
                    pressure_files.resize_with(count, || std::fs::File::open("/dev/null").unwrap());
                    println!("FDS {count}");
                } else if line == "FILL" {
                    loop {
                        match std::fs::File::open("/dev/null") {
                            Ok(file) => pressure_files.push(file),
                            Err(error) if error.raw_os_error() == Some(libc::EMFILE) => break,
                            Err(error) => panic!("FD pressure: {error}"),
                        }
                    }
                    println!("FILLED");
                } else if line == "RESTORE" {
                    rustix::process::setrlimit(rustix::process::Resource::Nofile, original_limit)
                        .unwrap();
                    pressure_files.clear();
                    println!("RESTORED");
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
        println!("READY");
        std::io::stdout().flush().unwrap();
        server
            .closed()
            .await
            .expect("control connection and pressure monitor");
    });
}

#[cfg(not(target_os = "android"))]
fn main() {
    panic!("控制互操作探针只用于 Android arm64");
}

#[cfg(target_os = "android")]
struct DatabaseCacheProbe;

#[cfg(target_os = "android")]
impl DatabaseCacheProbe {
    fn run(directory: &str) -> Result<(), Box<dyn std::error::Error>> {
        use a64shim::runtime::cache::CacheRuntime;
        use std::{
            io::{BufRead, BufReader},
            process::{Command, Stdio},
            time::Duration,
        };
        let executable = std::env::current_exe()?;
        for phase in ["started", "written", "committed"] {
            let mut child = Command::new(&executable)
                .args(["cache-publish", directory, phase])
                .stdout(Stdio::piped())
                .spawn()?;
            let output = child.stdout.take().expect("child stdout");
            let (sender, receiver) = std::sync::mpsc::channel();
            let observer = std::thread::spawn(move || {
                let mut line = String::new();
                let result = BufReader::new(output).read_line(&mut line);
                let _ = sender.send(result.map(|_| line));
            });
            let reply = receiver.recv_timeout(Duration::from_secs(5));
            let killed = child.kill();
            let _ = child.wait();
            observer.join().expect("publication observer");
            killed?;
            assert_eq!(reply??.trim(), format!("PAUSED {phase}"));
            let count = CacheRuntime::probe_persisted(
                std::path::Path::new(directory),
                &format!("interrupted-{phase}"),
            );
            assert_eq!(count, usize::from(phase == "committed"));
        }
        let mut children = Vec::new();
        for index in 0..8 {
            children.push(
                Command::new(&executable)
                    .args(["cache-save", directory, &(index % 4).to_string()])
                    .spawn()?,
            );
        }
        for mut child in children {
            assert!(child.wait()?.success(), "concurrent publisher failed");
        }
        assert_eq!(
            CacheRuntime::probe_persisted(std::path::Path::new(directory), "concurrent-probe",),
            4
        );
        eprintln!(
            "PASS database_cache multiprocess8 duplicate_content SIGKILL_started_written_committed"
        );
        Ok(())
    }
}

use super::*;

#[test]
fn initial_pressure_and_real_fd_rpc_follow_the_existing_contract() {
    futures_lite::future::block_on(Pair::within(async {
        let Pair {
            server,
            client,
            frames,
            mappings,
        } = Pair::new(Reply::Accept).await;
        let requests = async {
            let [limit, count, reserve] = Pair::first_frame(&frames).await;
            assert!(count > 0);
            assert!(limit <= i32::MAX as u32);
            assert_eq!(reserve, 64);
            let reply = client
                .call_method(
                    None::<&str>,
                    "/com/github/rosetta/Executor",
                    Some("org.freedesktop.DBus.Introspectable"),
                    "Introspect",
                    &(),
                )
                .await
                .unwrap();
            let xml: String = reply.body().deserialize().unwrap();
            assert!(xml.contains("FilesUpdated"));
            if let Ok(path) = std::env::var("SHIM_EMIT_DIR") {
                std::fs::create_dir_all(&path).unwrap();
                std::fs::write(
                    std::path::Path::new(&path).join("control-introspection.xml"),
                    xml,
                )
                .unwrap();
            }
            let file =
                rustix::fs::memfd_create(c"control-file-test", rustix::fs::MemfdFlags::CLOEXEC)
                    .unwrap();
            rustix::io::pwrite(&file, b"received ownership", 0).unwrap();
            for _ in 0..2 {
                let fd = rustix::io::fcntl_dupfd_cloexec(&file, 0).unwrap();
                let body = (
                    0u64,
                    1u64,
                    vec![(10u64, 0u32, 0u32)],
                    vec![(42u64, 10u64)],
                    Vec::<u64>::new(),
                    Vec::<u64>::new(),
                    vec![zbus::zvariant::OwnedFd::from(fd)],
                );
                let reply = client
                    .call_method(
                        None::<&str>,
                        "/com/github/rosetta/Executor",
                        Some("com.github.rosetta.MappingControl"),
                        "FilesUpdated",
                        &body,
                    )
                    .await
                    .unwrap();
                assert_eq!(reply.body().deserialize::<u64>().unwrap(), 1);
            }
            drop(file);
            assert_eq!(mappings.resource_count(), 1);
            let mapping = mappings.get(42).unwrap();
            let mut bytes = [0; 18];
            assert_eq!(
                rustix::io::pread(mapping.file(), &mut bytes, 0).unwrap(),
                bytes.len()
            );
            assert_eq!(&bytes, b"received ownership");
            let bad = (
                1u64,
                2u64,
                Vec::<(u64, u32, u32)>::new(),
                vec![(43u64, 999u64)],
                Vec::<u64>::new(),
                Vec::<u64>::new(),
                Vec::<zbus::zvariant::OwnedFd>::new(),
            );
            let error = client
                .call_method(
                    None::<&str>,
                    "/com/github/rosetta/Executor",
                    Some("com.github.rosetta.MappingControl"),
                    "FilesUpdated",
                    &bad,
                )
                .await
                .unwrap_err();
            assert!(error.to_string().contains("InvalidUpdate"));
            assert_eq!(mappings.resource_count(), 1);
            assert!(mappings.get(43).is_err());
            let retire = (
                1u64,
                2u64,
                Vec::<(u64, u32, u32)>::new(),
                Vec::<(u64, u64)>::new(),
                vec![42u64],
                vec![10u64],
                Vec::<zbus::zvariant::OwnedFd>::new(),
            );
            let reply = client
                .call_method(
                    None::<&str>,
                    "/com/github/rosetta/Executor",
                    Some("com.github.rosetta.MappingControl"),
                    "FilesUpdated",
                    &retire,
                )
                .await
                .unwrap();
            assert_eq!(reply.body().deserialize::<u64>().unwrap(), 2);
            assert_eq!(mappings.resource_count(), 0);
            assert_eq!(
                rustix::io::pread(mapping.file(), &mut bytes, 0).unwrap(),
                bytes.len()
            );
            client.clone().close().await.unwrap();
        };
        let (result, ()) = futures_lite::future::zip(server.run(), requests).await;
        result.unwrap();
    }));
}

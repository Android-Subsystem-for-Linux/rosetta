//! Test-only introspection exporter verifying `dbus-codegen-go` compatibility with
//! `h` (`OwnedFd`), `ah` (`Vec<OwnedFd>`), struct arrays `a(...)`, and FD-bearing signals.

use std::{env, fs, process};

use zbus::{OwnedFd as ZbusOwnedFd, object_server::SignalEmitter};

struct SmokeIface;

#[zbus::interface(name = "dev.asl.Smoke1")]
impl SmokeIface {
    #[zbus(out_args("seq", "out_fence"))]
    async fn commit(
        &self,
        _flags: u32,
        _planes: Vec<(u32, u32, i32)>,
        _fds: Vec<ZbusOwnedFd>,
    ) -> asl_dbus::Result<(u64, Vec<ZbusOwnedFd>)> {
        Ok((0, Vec::new()))
    }

    #[zbus(out_args("fd"))]
    async fn open_channel(&self) -> asl_dbus::Result<ZbusOwnedFd> {
        Err(asl_dbus::errno_to_dbus(asl_dbus::Errno::ENOSYS))
    }

    #[zbus(signal)]
    async fn flip_complete(
        emitter: &SignalEmitter<'_>,
        seq: u64,
        present_fence: Vec<ZbusOwnedFd>,
        release_handles: Vec<u32>,
        release_fences: Vec<ZbusOwnedFd>,
    ) -> zbus::Result<()>;
}

fn main() {
    let Some(out_path) = env::args().nth(1) else {
        eprintln!("usage: dbus-introspect-smoke <out.xml>");
        process::exit(2);
    };
    let xml = asl_dbus_contracts::render_introspection_node(&[&SmokeIface]);
    if let Err(err) = fs::write(&out_path, xml) {
        eprintln!("dbus-introspect-smoke: write {out_path}: {err}");
        process::exit(1);
    }
}

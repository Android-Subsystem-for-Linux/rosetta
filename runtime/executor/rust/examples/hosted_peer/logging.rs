struct Stderr;

impl log::Log for Stderr {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Debug
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            eprintln!(
                "hosted_peer pid={} {} {}: {}",
                std::process::id(),
                record.level(),
                record.target(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

pub(super) fn install() {
    // 在 ExecutionThread 的 Android logger 初始化前选定测试诊断目的地；
    // service 的具体 DecodeError/guest PC 必须随 child stderr 保存。
    log::set_logger(&Stderr).expect("standalone peer installs its only logger");
    let debug = std::env::var_os("SHIM_LOG").is_some_and(|level| level == "debug");
    log::set_max_level(if debug {
        log::LevelFilter::Debug
    } else {
        log::LevelFilter::Info
    });
}

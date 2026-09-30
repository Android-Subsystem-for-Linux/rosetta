//! 变换产物 dump 探针入口(direct-probes)。

fn main() {
    println!("== f128 复现块 ==");
    let rc4 = a64shim_probes::run_f128_repro();
    let _ = rc4;
    let rc1 = a64shim_probes::run_transform_dump_probe();
    println!("== 块模式 ==");
    let rc2 = a64shim_probes::run_transform_dump_block_probe();
    println!("== 执行模式 ==");
    let rc3 = a64shim_probes::run_transform_dump_exec_probe();
    let rc4 = a64shim_probes::run_f128_repro();
    let _ = rc4;
    std::process::exit(if rc1 == 0 && rc2 == 0 && rc3 == 0 {
        0
    } else {
        1
    });
}

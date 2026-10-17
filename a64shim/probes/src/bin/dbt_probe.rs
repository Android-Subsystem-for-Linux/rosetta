fn main() {
    let directory = std::env::args().nth(1).expect("用法: dbt_probe <缓存目录>");
    if directory == "loops" {
        a64shim_probes::production::region_loop_check().expect("区域循环现场探针");
        return;
    }
    if directory == "algorithms" {
        let cpu = std::env::args()
            .nth(2)
            .expect("用法: dbt_probe algorithms <CPU> [轮次]")
            .parse::<usize>()
            .expect("CPU 编号");
        let passes = std::env::args()
            .nth(3)
            .map_or(Ok(12), |value| value.parse::<usize>())
            .expect("测量轮次");
        a64shim_probes::production::algorithm_performance(cpu, passes).expect("产品算法隔离探针");
        return;
    }
    if directory == "box64" {
        let args: Vec<_> = std::env::args().collect();
        let path = args
            .get(2)
            .expect("用法: dbt_probe box64 <ELF> <CPU> <轮次> <checksum>");
        let cpu = args.get(3).expect("CPU").parse().expect("CPU 编号");
        let passes = args.get(4).expect("轮次").parse().expect("测量轮次");
        let expected = args.get(5).expect("checksum").parse().expect("校验值");
        a64shim_probes::production::box64_performance(path, cpu, passes, expected)
            .expect("Box64 原码隔离探针");
        return;
    }
    if directory == "branches" {
        let iterations = std::env::args()
            .nth(2)
            .map_or(Ok(4_000_000), |value| value.parse::<u64>())
            .expect("分支迭代数");
        a64shim_probes::production::branch_performance(iterations).expect("产品分支缓存探针");
        return;
    }
    match a64shim_probes::production::run(&directory) {
        Ok(result) => println!("{result}"),
        Err(error) => {
            eprintln!("FAIL: {error}");
            std::process::exit(1);
        }
    }
}

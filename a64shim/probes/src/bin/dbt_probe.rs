fn main() {
    let directory = std::env::args().nth(1).expect("用法: dbt_probe <缓存目录>");
    if directory == "loops" {
        a64shim_probes::production::region_loop_check().expect("区域循环现场探针");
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

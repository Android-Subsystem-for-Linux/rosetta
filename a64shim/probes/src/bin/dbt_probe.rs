fn main() {
    let directory = std::env::args().nth(1).expect("用法: dbt_probe <缓存目录>");
    match a64shim_probes::production::run(&directory) {
        Ok(result) => println!("{result}"),
        Err(error) => {
            eprintln!("FAIL: {error}");
            std::process::exit(1);
        }
    }
}

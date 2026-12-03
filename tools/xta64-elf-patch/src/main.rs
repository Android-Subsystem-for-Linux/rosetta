//! ELF64 `PT_INTERP` / `DT_RPATH` 修补与零 `libc++.so` 依赖门禁工具：
//! `xta64-elf-patch <input_elf> <output_elf> <interp>`。

mod elf;

use anyhow::{Context, Result, bail, ensure};
use std::{env, fs, path::PathBuf};

const USAGE: &str = "usage: xta64-elf-patch <input_elf> <output_elf> <interp>";

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let input = PathBuf::from(args.next().context(USAGE)?);
    let output = PathBuf::from(args.next().context(USAGE)?);
    let interp = args.next().context(USAGE)?;
    if args.next().is_some() {
        bail!(USAGE);
    }

    let mut data = fs::read(&input).with_context(|| format!("读取 {}", input.display()))?;
    elf::patch_bytes_and_audit(&mut data, &interp)?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent).with_context(|| format!("创建 {}", parent.display()))?;
    }
    fs::write(&output, &data).with_context(|| format!("写入 {}", output.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&output, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("设置执行权限 {}", output.display()))?;
    }
    ensure!(
        fs::metadata(&output)?.len() == data.len() as u64,
        "输出文件大小不一致: {}",
        output.display()
    );
    Ok(())
}

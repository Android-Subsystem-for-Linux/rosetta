//! Box64 兼容层的构建：只复制只读子模块，复用其 CMakeLists 生成 mainobj 静态库。
//! Box64 的源码清单、宏与链接设置只在它自己的 CMakeLists 维护，这里不复制第二份。

use anyhow::{Context, Result, bail};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub struct Prepared {
    source: PathBuf,
    build: PathBuf,
    compile_commands: PathBuf,
}

impl Prepared {
    pub fn compile_commands(&self) -> &Path {
        &self.compile_commands
    }
}

pub fn prepare(repo: &Path, out: &Path) -> Result<Prepared> {
    let box64 = repo.join("third_party/box64");
    let source = out.join("box64/source");
    let build = out.join("box64/build");
    let stamp_path = out.join("box64/source.stamp");
    let stamp = format!(
        "{}\n{}",
        git(&box64, &["rev-parse", "HEAD"])?,
        git(&box64, &["status", "--porcelain=v1"])?
    );
    if fs::read_to_string(&stamp_path).ok().as_deref() != Some(stamp.as_str()) {
        remove_dir(&source)?;
        remove_dir(&build)?;
        copy_tree(&box64, &source)?;
        fs::create_dir_all(source.join("tests"))?;
        fs::copy(
            box64.join("tests/box64-bash"),
            source.join("tests/box64-bash"),
        )?;
        fs::write(&stamp_path, stamp)?;
    }
    let compile_commands = build.join("compile_commands.json");
    Ok(Prepared {
        source,
        build,
        compile_commands,
    })
}

pub fn configure(repo: &Path, manifest: &Path, out: &Path, prepared: &Prepared) -> Result<()> {
    let epoch = git(
        &repo.join("third_party/box64"),
        &["log", "-1", "--format=%ct"],
    )?;
    let mut command = Command::new("cmake");
    command
        .arg("-S")
        .arg(&prepared.source)
        .arg("-B")
        .arg(&prepared.build)
        .arg("-G")
        .arg("Ninja")
        .arg(format!(
            "-DCMAKE_TOOLCHAIN_FILE={}",
            manifest.join("cmake/aarch64-linux-gnu.cmake").display()
        ))
        .arg(format!(
            "-DCMAKE_PROJECT_INCLUDE={}",
            manifest.join("cmake/xta64.cmake").display()
        ))
        .arg(format!("-DXTA64_MODULE_DIR={}", manifest.display()))
        .arg(format!("-DXTA64_INTEROP_DIR={}", out.display()))
        .args([
            "-DCMAKE_EXPORT_COMPILE_COMMANDS=ON",
            "-DCMAKE_BUILD_TYPE=RelWithDebInfo",
            "-DARM64=ON",
            "-DARM_DYNAREC=OFF",
            "-DBOX32=OFF",
            "-DNOGIT=ON",
            "-DNO_LIB_INSTALL=ON",
            "-DNO_CONF_INSTALL=ON",
        ])
        .env("SOURCE_DATE_EPOCH", epoch.trim());
    run(&mut command, "configure Box64")
}

pub fn build(prepared: &Prepared) -> Result<()> {
    let mut command = Command::new("cmake");
    command
        .arg("--build")
        .arg(&prepared.build)
        .args(["--target", "xta64_mainobj"]);
    run(&mut command, "build Box64 mainobj")
}

pub fn link_args(prepared: &Prepared) -> Result<()> {
    let text = fs::read_to_string(prepared.build.join("xta64_link.txt"))
        .context("读取 Box64 链接设置；CMake 注入未运行")?;
    let mut libraries = Vec::new();
    let mut options = Vec::new();
    let mut flags = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "LIBRARIES" => libraries.extend(value.split(';').map(str::to_owned)),
            "OPTIONS" => options.extend(value.split(';').map(str::to_owned)),
            "FLAGS" => flags.extend(shlex::split(value).context("拆分 Box64 LINK_FLAGS")?),
            _ => {}
        }
    }
    let archive = prepared.build.join("libxta64_mainobj.a");
    // 只有 loader 链接 Box64；浮点探针只测 Rust 的转换函数，不引入兼容层。
    let argument = |argument: &str| println!("cargo:rustc-link-arg-bin=loader={argument}");
    // Box64 的 wrapped 库经 dlsym 解析本进程导出的符号；旧 loader 由 CMake 的
    // ENABLE_EXPORTS 提供同样的 --export-dynamic。
    argument("-Wl,--export-dynamic");
    argument("-Wl,--whole-archive");
    argument(&archive.display().to_string());
    argument("-Wl,--no-whole-archive");
    for option in options {
        if let Some(option) = option.strip_prefix("LINKER:") {
            argument(&format!("-Wl,{option}"));
        } else if !option.is_empty() {
            argument(&option);
        }
    }
    for flag in flags {
        argument(&flag);
    }
    for library in libraries {
        let library = library.strip_prefix("-l").unwrap_or(&library);
        if library.is_empty()
            || matches!(
                library,
                "mainobj" | "interpreter" | "dynarec" | "xta64_mainobj"
            )
        {
            continue;
        }
        argument(&format!("-l{library}"));
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("创建 {}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("读取 {}", from.display()))? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        if path == from.join(".git") || path == from.join("tests") {
            continue;
        }
        let destination = to.join(&name);
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            let target = fs::read_link(&path)?;
            let _ = fs::remove_file(&destination);
            std::os::unix::fs::symlink(&target, &destination)
                .with_context(|| format!("复制符号链接 {}", path.display()))?;
        } else if file_type.is_dir() {
            copy_tree(&path, &destination)?;
        } else if file_type.is_file() {
            fs::copy(&path, &destination).with_context(|| format!("复制 {}", path.display()))?;
            fs::set_permissions(&destination, fs::metadata(&path)?.permissions())?;
        } else {
            bail!("Box64 源码中出现非普通文件: {}", path.display());
        }
    }
    Ok(())
}

fn remove_dir(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("删除 {}", path.display())),
    }
}

fn git(directory: &Path, arguments: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .output()
        .context("运行 git")?;
    if !output.status.success() {
        bail!(
            "git {} 失败: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8(output.stdout).context("git 输出不是 UTF-8")
}

fn run(command: &mut Command, what: &str) -> Result<()> {
    let output = command.output().with_context(|| format!("运行 {what}"))?;
    if !output.status.success() {
        bail!(
            "{what} 失败: {}\n{}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

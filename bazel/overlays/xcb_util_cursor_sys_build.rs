use std::env;
use std::io;
use std::path::PathBuf;

fn main() -> io::Result<()> {
    println!("cargo:rustc-link-lib=xcb-cursor");
    println!("cargo:rerun-if-env-changed=XCB_SYSROOT_MARKER");

    let marker = env::var_os("XCB_SYSROOT_MARKER")
        .ok_or_else(|| io::Error::other("XCB_SYSROOT_MARKER is required"))?;
    let marker_path = PathBuf::from(marker);
    let sysroot = marker_path
        .parent()
        .ok_or_else(|| io::Error::other("XCB_SYSROOT_MARKER has no parent directory"))?;

    let target = env::var("TARGET").map_err(|_| io::Error::other("TARGET is required"))?;
    let multiarch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "aarch64-linux-gnu",
        Ok("x86_64") => "x86_64-linux-gnu",
        other => {
            return Err(io::Error::other(format!(
                "unsupported xcb-util-cursor-sys target arch: {other:?}"
            )));
        }
    };

    let clang_args = [
        format!("--target={target}"),
        format!("--sysroot={}", sysroot.display()),
        format!(
            "-isystem{}",
            sysroot.join("usr/include").join(multiarch).display()
        ),
        format!("-isystem{}", sysroot.join("usr/include").display()),
    ];

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    bindgen::Builder::default()
        .clang_args(&clang_args)
        .header_contents("wrapper.h", "#include <xcb/xcb_cursor.h>\n")
        .allowlist_function("xcb_cursor_.*")
        .allowlist_type("xcb_cursor_.*")
        .allowlist_var("xcb_cursor_.*")
        .blocklist_type("xcb_connection_t")
        .prepend_enum_name(false)
        .layout_tests(false)
        .generate()
        .map_err(io::Error::other)?
        .write_to_file(out_dir.join("bindings.rs"))?;

    Ok(())
}

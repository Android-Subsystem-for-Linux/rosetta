use gl_generator::{Cmd, Registry, generators};
use std::io::{self, Write};

fn prelude(out: &mut impl Write, r: &Registry) -> io::Result<()> {
    writeln!(
        out,
        "mod __gl_imports {{ pub use std::os::raw; }} pub mod types {{"
    )?;
    generators::gen_types(r.api, out)?;
    writeln!(out, "}}")?;
    for en in &r.enums {
        generators::gen_enum_item(en, "types::", out)?;
    }
    Ok(())
}

fn signature(cmd: &Cmd, names: bool, types: bool) -> String {
    generators::gen_parameters(cmd, names, types).join(", ")
}

fn symbol_lookup(out: &mut impl Write, r: &Registry, prefix: &str) -> io::Result<()> {
    writeln!(
        out,
        "pub(crate) fn exported(name: &[u8]) -> *mut std::ffi::c_void {{ match name {{"
    )?;
    for cmd in &r.cmds {
        let name = format!("{prefix}{}", cmd.proto.ident);
        writeln!(out, "b\"{name}\" => {name} as *mut std::ffi::c_void,")?;
    }
    writeln!(out, "_ => std::ptr::null_mut(), }} }}")
}

pub fn glx(out: &mut impl Write, api: &Registry) -> io::Result<()> {
    prelude(out, api)?;
    for cmd in &api.cmds {
        let n = &cmd.proto.ident;
        writeln!(
            out,
            "#[unsafe(no_mangle)] pub(crate) unsafe extern \"system\" fn glX{n}({}) -> {} {{
            // SAFETY: forwards the pointer contract of this GLX command.
            unsafe {{ crate::glx::{n}({}) }} }}",
            signature(cmd, true, true),
            cmd.proto.ty,
            signature(cmd, true, false)
        )?;
    }
    symbol_lookup(out, api, "glX")
}

pub fn egl(out: &mut impl Write, api: &Registry) -> io::Result<()> {
    prelude(out, api)?;
    writeln!(out, "unsafe extern \"C\" {{")?;
    for cmd in &api.cmds {
        writeln!(
            out,
            "pub fn egl{}({}) -> {};",
            cmd.proto.ident,
            signature(cmd, true, true),
            cmd.proto.ty
        )?;
    }
    writeln!(out, "}}")
}

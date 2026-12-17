//! Rosetta graphics contract probe and regression gate (`gfxbench`).
//! Emits one JSONL record per probe case on stdout.

#[cfg(target_os = "linux")]
mod cases_buffer_storage;
mod cases_compressed;
mod cases_core;
#[cfg(target_os = "linux")]
mod cases_guest;
#[cfg(target_os = "linux")]
mod cases_kms;
#[cfg(target_os = "linux")]
mod drm_kms;
mod gl_helpers;
mod gl_sys;
mod stats;

use crate::gl_helpers::{EglEnv, EglTarget};
use crate::gl_sys::{LoadedEgl, LoadedGles};
use crate::stats::BenchRecord;
use std::io::Write;
use std::process::ExitCode;

#[derive(Debug)]
struct Cli {
    suite: String,
    contexts: u32,
    frames: u32,
    kms_frames: u32,
    leak_cycles: u32,
}

impl Default for Cli {
    fn default() -> Self {
        Self {
            suite: "core".to_string(),
            contexts: 48,
            frames: 60,
            kms_frames: 200,
            leak_cycles: 8,
        }
    }
}

fn parse_args() -> Result<Cli, String> {
    let mut cli = Cli::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--suite" => cli.suite = it.next().ok_or("--suite requires a value")?,
            "--contexts" => {
                cli.contexts = it
                    .next()
                    .ok_or("--contexts requires a value")?
                    .parse()
                    .map_err(|_| "invalid --contexts")?;
            }
            "--frames" => {
                cli.frames = it
                    .next()
                    .ok_or("--frames requires a value")?
                    .parse()
                    .map_err(|_| "invalid --frames")?;
            }
            "--kms-frames" => {
                cli.kms_frames = it
                    .next()
                    .ok_or("--kms-frames requires a value")?
                    .parse()
                    .map_err(|_| "invalid --kms-frames")?;
            }
            "--leak-cycles" => {
                cli.leak_cycles = it
                    .next()
                    .ok_or("--leak-cycles requires a value")?
                    .parse()
                    .map_err(|_| "invalid --leak-cycles")?;
            }
            "-h" | "--help" => {
                println!(
                    "usage: gfxbench [--suite core|guest|all|leak-cycles|case:<NAME>] \
                     [--contexts 48] [--frames 60] [--kms-frames 200] [--leak-cycles 8]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(cli)
}

fn emit(rec: &BenchRecord) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", rec.to_jsonl());
    let _ = out.flush();
}

fn select_cases(suite: &str) -> Result<Vec<&str>, String> {
    if let Some(single) = suite.strip_prefix("case:") {
        return Ok(vec![single]);
    }
    match suite {
        "core" => Ok(vec![
            "context_capacity",
            "cross_group_image",
            "concurrent_pipe_latency",
            "compressed_textures",
        ]),
        "guest" => Ok(vec![
            "desktop_gl_mobileglues",
            "persistent_buffer_storage",
            "kms_scanout_xrgb8888",
            "kms_scanout_abgr8888",
        ]),
        "all" => Ok(vec![
            "context_capacity",
            "cross_group_image",
            "concurrent_pipe_latency",
            "compressed_textures",
            "desktop_gl_mobileglues",
            "persistent_buffer_storage",
            "kms_scanout_xrgb8888",
            "kms_scanout_abgr8888",
        ]),
        other => Err(format!("unknown --suite value: {other}")),
    }
}

fn run_selected(
    cli: &Cli,
    egl: &'static LoadedEgl,
    gles: &'static LoadedGles,
) -> Result<bool, String> {
    #[cfg(target_os = "linux")]
    if cli.suite == "leak-cycles" {
        cases_kms::run_leak_cycles(egl, gles, cli.leak_cycles)?;
        return Ok(true);
    }

    let cases = select_cases(&cli.suite)?;

    let needs_default_env = cases.iter().any(|c| {
        matches!(
            *c,
            "context_capacity"
                | "cross_group_image"
                | "concurrent_pipe_latency"
                | "compressed_textures"
        )
    });
    let env = if needs_default_env {
        Some(EglEnv::init(egl, EglTarget::DefaultGles)?)
    } else {
        None
    };

    let mut all_ok = true;
    for case in cases {
        let rec = match case {
            "context_capacity" => {
                cases_core::run_context_capacity(egl, gles, env.as_ref().unwrap(), cli.contexts)
            }
            "cross_group_image" => {
                cases_core::run_cross_group_image(egl, gles, env.as_ref().unwrap())
            }
            "concurrent_pipe_latency" => cases_core::run_concurrent_pipe_latency(
                egl,
                gles,
                env.as_ref().unwrap(),
                cli.frames.max(60),
            ),
            "compressed_textures" => cases_compressed::run_compressed_textures(
                egl,
                gles,
                env.as_ref().unwrap(),
                cli.frames,
            ),
            #[cfg(target_os = "linux")]
            "desktop_gl_mobileglues" => cases_guest::run_desktop_gl_mobileglues(egl, cli.frames),
            #[cfg(target_os = "linux")]
            "persistent_buffer_storage" => {
                cases_buffer_storage::run_persistent_buffer_storage(egl, gles, cli.frames)
            }
            #[cfg(target_os = "linux")]
            "kms_scanout_xrgb8888" => cases_kms::run_kms_xrgb(egl, gles, cli.kms_frames),
            #[cfg(target_os = "linux")]
            "kms_scanout_abgr8888" => cases_kms::run_kms_abgr(egl, gles, cli.kms_frames),
            #[cfg(not(target_os = "linux"))]
            "desktop_gl_mobileglues"
            | "persistent_buffer_storage"
            | "kms_scanout_xrgb8888"
            | "kms_scanout_abgr8888" => {
                BenchRecord::failure(case, "guest-only probe requires Linux container")
            }
            other => return Err(format!("unknown probe case: {other}")),
        };
        if !rec.ok {
            all_ok = false;
        }
        emit(&rec);
    }
    Ok(all_ok)
}

fn main() -> ExitCode {
    let cli = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("gfxbench: {e}");
            return ExitCode::from(2);
        }
    };
    let egl = match LoadedEgl::load() {
        Ok(api) => Box::leak(Box::new(api)),
        Err(e) => {
            eprintln!("gfxbench: {e}");
            return ExitCode::from(1);
        }
    };
    let gles = match LoadedGles::load(egl) {
        Ok(api) => Box::leak(Box::new(api)),
        Err(e) => {
            eprintln!("gfxbench: {e}");
            return ExitCode::from(1);
        }
    };
    match run_selected(&cli, egl, gles) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("gfxbench: {e}");
            ExitCode::from(1)
        }
    }
}

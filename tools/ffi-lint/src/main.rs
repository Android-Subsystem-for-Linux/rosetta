//! AST lint gate banning hand-written Rust `extern { ... }` C/C++ FFI blocks.
//!
//! External C/C++ bindings must be generated with `bindgen` or `cxx`.
//! Only three narrow cases are permitted:
//! 1. `#[cxx::bridge]` modules.
//! 2. Internal assembly symbols defined in `global_asm!` within the same crate.
//! 3. Paths explicitly passed via `--allow-file=<path>`.

use anyhow::{Context, Result, bail};
use proc_macro2::{TokenStream, TokenTree};
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::Path,
    process::ExitCode,
    sync::LazyLock,
};
use syn::{
    Attribute, Expr, ExprLit, ForeignItem, ItemForeignMod, ItemMod, Lit, LitStr, Macro,
    visit::{self, Visit},
};

static ASM_LABEL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)(?:^|;)[ \t]*([A-Za-z_][A-Za-z0-9_]*)[ \t]*:").unwrap());
static ASM_GLOBAL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\.globl|\.global)[ \t]+([A-Za-z_][A-Za-z0-9_]*)").unwrap());

struct ExternBlock {
    line: usize,
    abi: String,
    symbols: Vec<Result<String, &'static str>>,
}

struct Scanner<'a> {
    base_dir: &'a Path,
    asm_symbols: HashSet<String>,
    extern_blocks: Vec<ExternBlock>,
    errors: Vec<anyhow::Error>,
}

impl<'ast> Visit<'ast> for Scanner<'_> {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if is_cxx_bridge(&node.attrs) {
            return;
        }
        visit::visit_item_mod(self, node);
    }

    fn visit_macro(&mut self, node: &'ast Macro) {
        if node
            .path
            .segments
            .last()
            .is_some_and(|seg| seg.ident == "global_asm")
        {
            collect_asm_tokens(
                node.tokens.clone(),
                self.base_dir,
                &mut self.asm_symbols,
                &mut self.errors,
            );
        }
        visit::visit_macro(self, node);
    }

    fn visit_item_foreign_mod(&mut self, node: &'ast ItemForeignMod) {
        let abi = node
            .abi
            .name
            .as_ref()
            .map_or_else(|| "C".to_owned(), LitStr::value);
        let symbols = node
            .items
            .iter()
            .map(|item| match item {
                ForeignItem::Fn(f) => {
                    Ok(link_name(&f.attrs).unwrap_or_else(|| f.sig.ident.to_string()))
                }
                ForeignItem::Static(s) => {
                    Ok(link_name(&s.attrs).unwrap_or_else(|| s.ident.to_string()))
                }
                ForeignItem::Type(_) => Err("<type>"),
                ForeignItem::Macro(_) => Err("<macro>"),
                ForeignItem::Verbatim(_) => Err("<verbatim>"),
                _ => Err("<item>"),
            })
            .collect();
        self.extern_blocks.push(ExternBlock {
            line: node.abi.extern_token.span.start().line,
            abi,
            symbols,
        });
    }
}

fn is_cxx_bridge(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        let mut segs = attr.path().segments.iter();
        matches!(
            (segs.next(), segs.next(), segs.next()),
            (Some(a), Some(b), None) if a.ident == "cxx" && b.ident == "bridge"
        )
    })
}

fn link_name(attrs: &[Attribute]) -> Option<String> {
    attrs.iter().find_map(|attr| {
        if !attr.path().is_ident("link_name") {
            return None;
        }
        let nv = attr.meta.require_name_value().ok()?;
        match &nv.value {
            Expr::Lit(ExprLit {
                lit: Lit::Str(s), ..
            }) => Some(s.value()),
            _ => None,
        }
    })
}

fn extract_asm_symbols(text: &str, out: &mut HashSet<String>) {
    for re in [&*ASM_LABEL_RE, &*ASM_GLOBAL_RE] {
        for cap in re.captures_iter(text) {
            out.insert(cap[1].to_owned());
        }
    }
}

fn collect_asm_tokens(
    tokens: TokenStream,
    base_dir: &Path,
    out: &mut HashSet<String>,
    errors: &mut Vec<anyhow::Error>,
) {
    let mut iter = tokens.into_iter().peekable();
    while let Some(tt) = iter.next() {
        match tt {
            TokenTree::Ident(ident) if ident == "concat" || ident == "include_str" => {
                if !matches!(iter.peek(), Some(TokenTree::Punct(p)) if p.as_char() == '!') {
                    continue;
                }
                iter.next();
                let Some(TokenTree::Group(group)) = iter.next() else {
                    continue;
                };
                if ident == "concat" {
                    collect_asm_tokens(group.stream(), base_dir, out, errors);
                } else {
                    let parsed = syn::parse2::<LitStr>(group.stream())
                        .with_context(|| format!("invalid include_str! in {}", base_dir.display()))
                        .and_then(|lit| {
                            let path = base_dir.join(lit.value());
                            fs::read_to_string(&path).with_context(|| {
                                format!("failed to read included asm {}", path.display())
                            })
                        });
                    match parsed {
                        Ok(text) => extract_asm_symbols(&text, out),
                        Err(err) => errors.push(err),
                    }
                }
            }
            TokenTree::Literal(lit) => {
                if let Ok(lit_str) = syn::parse2::<LitStr>(TokenTree::Literal(lit).into()) {
                    extract_asm_symbols(&lit_str.value(), out);
                }
            }
            _ => {}
        }
    }
}

fn normalize_path(path: &str) -> String {
    let norm = path.replace('\\', "/");
    norm.strip_prefix("./").unwrap_or(&norm).to_owned()
}

fn crate_key(norm_path: &str) -> String {
    if let Some((prefix, _)) = norm_path.split_once("/src/") {
        prefix.to_owned()
    } else {
        Path::new(norm_path)
            .parent()
            .map_or_else(String::new, |p| p.to_string_lossy().into_owned())
    }
}

fn parse_args(raw: impl IntoIterator<Item = String>) -> Result<(HashSet<String>, Vec<String>)> {
    let mut expanded = Vec::new();
    for arg in raw {
        if let Some(argfile) = arg.strip_prefix('@') {
            let content = fs::read_to_string(argfile)
                .with_context(|| format!("failed to read argfile {argfile}"))?;
            for line in content.lines().map(str::trim).filter(|l| !l.is_empty()) {
                expanded.push(line.to_owned());
            }
        } else {
            expanded.push(arg);
        }
    }

    let mut allowed = HashSet::new();
    let mut files = Vec::new();
    let mut iter = expanded.into_iter();
    while let Some(arg) = iter.next() {
        if let Some(path) = arg.strip_prefix("--allow-file=") {
            allowed.insert(normalize_path(path));
        } else if arg == "--allow-file" {
            let path = iter.next().context("--allow-file requires a path")?;
            allowed.insert(normalize_path(&path));
        } else if arg.starts_with("--") {
            bail!("unknown flag: {arg}");
        } else {
            files.push(arg);
        }
    }
    if files.is_empty() {
        bail!("usage: ffi-lint [--allow-file=<path>]... <file.rs>...");
    }
    Ok((allowed, files))
}

fn scan_source(source: &str, base_dir: &Path) -> Result<(HashSet<String>, Vec<ExternBlock>)> {
    let syntax = syn::parse_file(source)?;
    let mut scanner = Scanner {
        base_dir,
        asm_symbols: HashSet::new(),
        extern_blocks: Vec::new(),
        errors: Vec::new(),
    };
    scanner.visit_file(&syntax);
    if let Some(err) = scanner.errors.into_iter().next() {
        return Err(err);
    }
    Ok((scanner.asm_symbols, scanner.extern_blocks))
}

fn check_files(allowed: &HashSet<String>, files: &[String]) -> Result<Vec<String>> {
    let mut scanned: Vec<(String, Vec<ExternBlock>)> = Vec::with_capacity(files.len());
    let mut asm_by_crate: HashMap<String, HashSet<String>> = HashMap::new();

    for raw_path in files {
        let norm = normalize_path(raw_path);
        let source_path = Path::new(raw_path);
        let source = fs::read_to_string(source_path)
            .with_context(|| format!("failed to read {raw_path}"))?;
        let base_dir = source_path.parent().unwrap_or_else(|| Path::new("."));
        let (asm_symbols, extern_blocks) = scan_source(&source, base_dir)
            .with_context(|| format!("failed to parse {raw_path}"))?;
        if !asm_symbols.is_empty() {
            asm_by_crate
                .entry(crate_key(&norm))
                .or_default()
                .extend(asm_symbols);
        }
        scanned.push((norm, extern_blocks));
    }

    let mut violations = Vec::new();
    for (norm, blocks) in scanned {
        if allowed.contains(&norm) {
            continue;
        }
        let crate_asm = asm_by_crate.get(&crate_key(&norm));
        for block in blocks {
            let unverified: Vec<&str> = block
                .symbols
                .iter()
                .filter_map(|sym| match sym {
                    Ok(name) if crate_asm.is_some_and(|set| set.contains(name)) => None,
                    Ok(name) => Some(name.as_str()),
                    Err(kind) => Some(kind),
                })
                .collect();
            if block.symbols.is_empty() || !unverified.is_empty() {
                let mut detail = if unverified.is_empty() {
                    "<empty block>".to_owned()
                } else {
                    unverified
                        .iter()
                        .take(8)
                        .copied()
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                if unverified.len() > 8 {
                    detail.push_str(&format!(", ... (+{} more)", unverified.len() - 8));
                }
                violations.push(format!(
                    "{norm}:{}: hand-written `extern \"{}\" {{ ... }}` for C/external \
                     symbols ({detail}); generate bindings with `bindgen` or `cxx` instead",
                    block.line, block.abi
                ));
            }
        }
    }
    Ok(violations)
}

fn main() -> Result<ExitCode> {
    let (allowed, files) = parse_args(env::args().skip(1))?;
    let violations = check_files(&allowed, &files)?;
    if violations.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!("Found prohibited hand-written Rust C FFI blocks:");
    for v in violations {
        eprintln!("  {v}");
    }
    Ok(ExitCode::FAILURE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_ffi_policy() {
        let dir = env::temp_dir().join(format!("ffi_lint_test_{}", std::process::id()));
        fs::create_dir_all(dir.join("crate_a/src")).unwrap();
        fs::write(
            dir.join("crate_a/src/asm.S"),
            ".global asm_entry\nasm_entry:\nret\n",
        )
        .unwrap();
        let src = dir.join("crate_a/src/lib.rs");
        fs::write(
            &src,
            r#"
core::arch::global_asm!(concat!(include_str!("asm.S"), "\nlocal_stub:\nret\n"));

#[cxx::bridge(namespace = "asl")]
mod ffi {
    extern "Rust" { fn rust_cb(); }
    unsafe extern "C++" { fn cpp_ok(); }
}

unsafe extern "C" {
    fn asm_entry();
    #[link_name = "local_stub"]
    fn stub_alias();
}

unsafe extern "C++" { fn rogue_cpp(); }
extern "C" { fn rogue_c(); }
"#,
        )
        .unwrap();

        let violations =
            check_files(&HashSet::new(), &[src.to_string_lossy().into_owned()]).unwrap();
        fs::remove_dir_all(&dir).unwrap();

        assert_eq!(violations.len(), 2, "{violations:?}");
        assert!(violations[0].contains("rogue_cpp"), "{}", violations[0]);
        assert!(violations[1].contains("rogue_c"), "{}", violations[1]);
    }

    #[test]
    fn supports_argfile_allow_file_and_flags_empty_extern_block() {
        let dir = env::temp_dir().join(format!("ffi_lint_extra_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let allowed_file = dir.join("allowed.rs");
        let empty_file = dir.join("empty.rs");
        let argfile = dir.join("args.txt");
        fs::write(&allowed_file, "unsafe extern \"C\" { fn external_ok(); }\n").unwrap();
        fs::write(&empty_file, "unsafe extern \"C\" {}\n").unwrap();
        fs::write(
            &argfile,
            format!(
                "--allow-file={}\n{}\n{}\n",
                allowed_file.display(),
                allowed_file.display(),
                empty_file.display()
            ),
        )
        .unwrap();

        let (allowed, files) = parse_args([format!("@{}", argfile.display())]).unwrap();
        let violations = check_files(&allowed, &files).unwrap();
        fs::remove_dir_all(&dir).unwrap();

        assert_eq!(violations.len(), 1, "{violations:?}");
        assert!(violations[0].contains("<empty block>"), "{}", violations[0]);
    }

    #[test]
    fn rejects_unknown_flag_and_missing_files() {
        assert!(parse_args(["--bogus".to_owned(), "a.rs".to_owned()]).is_err());
        assert!(parse_args(["--allow-file=a.rs".to_owned()]).is_err());
    }
}

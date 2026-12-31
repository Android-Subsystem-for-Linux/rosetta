"""M5 gate: forbid host-JVM / test-only intrusions inside production sources."""

from __future__ import annotations

import re
from pathlib import Path

VIOLATION_CODE = "M5_NO_HOST_TEST_PROD_INTRUSION"

_KT_HOST_PROBE_RE = re.compile(
    r"\bObsoleteSdkInt\b"
    r"|\bSDK_INT\s*(?:==|!=|>)\s*0\b"
    r"|\b0\s*(?:==|!=|<)\s*(?:Build\.VERSION\.)?SDK_INT\b"
    r"|\bmockable_android_jar\b"
)
_TEST_HOOK_DECL_RE = re.compile(
    r"\b(?:[A-Za-z_][A-Za-z0-9_]*ForTest(?:ing)?|forTest(?:ing)?"
    r"|VisibleForTesting|new_host_test|testCacheFactory|testRestoringCallback)\b"
)
_RUST_CFG_RE = re.compile(r"^cfg\s*\((.*)\)$", re.DOTALL)
_RUST_NOT_ANDROID_RE = re.compile(r'not\s*\(\s*target_os\s*=\s*"android"\s*\)')
_RUST_FN_RE = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\b")
_IDENT_CHAR_RE = re.compile(r"[A-Za-z0-9_]")


def _fmt(subject: str, detail: str) -> str:
    return f"[{VIOLATION_CODE}] {subject}: {detail}"


def is_production_source(rel: str) -> bool:
    """Returns True for handwritten production .kt/.go/.rs sources outside test trees."""
    norm = rel.removeprefix("./")
    if norm.startswith("tests/"):
        return False
    if norm.endswith(".kt"):
        return (
            "/src/test/" not in norm
            and "/src/androidTest/" not in norm
            and not norm.startswith(("src/test/", "src/androidTest/"))
        )
    if norm.endswith(".go"):
        return not norm.endswith(
            (
                "_test.go",
                ".pb.go",
                "_state_autogen.go",
                "abi_generated.go",
                "dbus_generated.go",
            )
        )
    if norm.endswith(".rs"):
        return "/tests/" not in norm and not norm.startswith("tests/")
    return False


def _skip_rust_token(src: str, i: int) -> int:
    """If src[i:] begins a Rust comment, string, raw string, or char literal, returns end index."""
    n = len(src)
    ch = src[i]
    if ch == "/" and i + 1 < n:
        nxt = src[i + 1]
        if nxt == "/":
            nl = src.find("\n", i + 2)
            return n if nl == -1 else nl
        if nxt == "*":
            depth = 1
            j = i + 2
            while j + 1 < n and depth > 0:
                if src[j] == "/" and src[j + 1] == "*":
                    depth += 1
                    j += 2
                elif src[j] == "*" and src[j + 1] == "/":
                    depth -= 1
                    j += 2
                else:
                    j += 1
            return j if depth == 0 else n
    if ch == '"':
        j = i + 1
        while j < n:
            if src[j] == "\\":
                j += 2
            elif src[j] == '"':
                return j + 1
            else:
                j += 1
        return n
    raw_end = _skip_rust_raw_string(src, i)
    if raw_end > i:
        return raw_end
    if ch == "'":
        if i + 1 < n and src[i + 1] == "\\":
            j = i + 2
            while j < n and src[j] != "'" and src[j] != "\n":
                j += 1
            return j + 1 if j < n and src[j] == "'" else j
        if i + 2 < n and src[i + 2] == "'" and src[i + 1] not in ("'", "\n"):
            return i + 3
    return i


def _skip_rust_raw_string(src: str, i: int) -> int:
    n = len(src)
    if i > 0 and _IDENT_CHAR_RE.match(src[i - 1]):
        return i
    if src[i] == "r":
        r_pos = i
    elif src[i : i + 2] in ("br", "cr"):
        r_pos = i + 1
    else:
        return i
    j = r_pos + 1
    hashes = 0
    while j < n and src[j] == "#":
        hashes += 1
        j += 1
    if j >= n or src[j] != '"':
        return i
    closing = '"' + ("#" * hashes)
    end = src.find(closing, j + 1)
    return n if end == -1 else end + len(closing)


def _find_matching_delim(src: str, start: int, open_ch: str, close_ch: str) -> int:
    n = len(src)
    depth = 1
    i = start + 1
    while i < n and depth > 0:
        skipped = _skip_rust_token(src, i)
        if skipped > i:
            i = skipped
            continue
        if src[i] == open_ch:
            depth += 1
        elif src[i] == close_ch:
            depth -= 1
        i += 1
    return i


def _find_rust_item_end(src: str, start: int) -> int:
    """Finds the end index of the Rust item following an outer attribute."""
    n = len(src)
    i = start
    while i < n:
        skipped = _skip_rust_token(src, i)
        if skipped > i:
            i = skipped
            continue
        ch = src[i]
        if ch.isspace():
            i += 1
            continue
        if ch == "#" and i + 1 < n and src[i + 1] == "[":
            i = _find_matching_delim(src, i + 1, "[", "]")
            continue
        if ch == "(":
            i = _find_matching_delim(src, i, "(", ")")
            continue
        if ch == "[":
            i = _find_matching_delim(src, i, "[", "]")
            continue
        if ch == "{":
            return _find_matching_delim(src, i, "{", "}")
        if ch == ";":
            return i + 1
        i += 1
    return n


def _iter_rust_cfg_attrs(src: str) -> list[tuple[int, int, str]]:
    """Returns (attr_start, attr_end, cfg_expr) for every outer #[cfg(...)] attribute."""
    out: list[tuple[int, int, str]] = []
    n = len(src)
    i = 0
    while i < n:
        skipped = _skip_rust_token(src, i)
        if skipped > i:
            i = skipped
            continue
        if src[i] == "#" and i + 1 < n and src[i + 1] == "[":
            end = _find_matching_delim(src, i + 1, "[", "]")
            inner = src[i + 2 : end - 1].strip()
            m = _RUST_CFG_RE.match(inner)
            if m is not None:
                out.append((i, end, m.group(1).strip()))
            i = end
            continue
        i += 1
    return out


def _split_top_level_commas(expr: str) -> list[str]:
    parts: list[str] = []
    depth = 0
    start = 0
    i = 0
    n = len(expr)
    while i < n:
        skipped = _skip_rust_token(expr, i)
        if skipped > i:
            i = skipped
            continue
        if expr[i] == "(":
            depth += 1
        elif expr[i] == ")":
            depth -= 1
        elif expr[i] == "," and depth == 0:
            parts.append(expr[start:i].strip())
            start = i + 1
        i += 1
    tail = expr[start:].strip()
    if tail:
        parts.append(tail)
    return parts


def _cfg_is_test_only(expr: str) -> bool:
    clean = expr.strip()
    if clean == "test":
        return True
    if clean.startswith("all") and clean.endswith(")"):
        rest = clean[3:].lstrip()
        if rest.startswith("("):
            inner = rest[1:-1]
            return any(_cfg_is_test_only(arg) for arg in _split_top_level_commas(inner))
    return False


def _blank_spans(src: str, spans: list[tuple[int, int]]) -> str:
    if not spans:
        return src
    chars = list(src)
    for start, end in spans:
        for idx in range(start, min(end, len(chars))):
            if chars[idx] != "\n":
                chars[idx] = " "
    return "".join(chars)


def strip_rust_cfg_test(src: str) -> str:
    """Blanks out #[cfg(test)] / #[cfg(all(test, ...))] items while preserving line numbers."""
    spans: list[tuple[int, int]] = []
    covered_end = 0
    for attr_start, attr_end, cfg_expr in _iter_rust_cfg_attrs(src):
        if attr_start < covered_end:
            continue
        if _cfg_is_test_only(cfg_expr):
            item_end = _find_rust_item_end(src, attr_end)
            spans.append((attr_start, item_end))
            covered_end = item_end
    return _blank_spans(src, spans)


def _strip_rust_comments(src: str) -> str:
    spans: list[tuple[int, int]] = []
    n = len(src)
    i = 0
    while i < n:
        if src[i] == "/" and i + 1 < n and src[i + 1] in ("/", "*"):
            end = _skip_rust_token(src, i)
            spans.append((i, end))
            i = end
            continue
        skipped = _skip_rust_token(src, i)
        i = skipped if skipped > i else i + 1
    return _blank_spans(src, spans)


def _check_rust_non_android_test_fns(
    rel: str,
    prod_src: str,
    reported_lines: set[int],
    errors: list[str],
) -> None:
    for _attr_start, attr_end, cfg_expr in _iter_rust_cfg_attrs(prod_src):
        if _RUST_NOT_ANDROID_RE.search(cfg_expr) is None:
            continue
        item_end = _find_rust_item_end(prod_src, attr_end)
        item_code = _strip_rust_comments(prod_src[attr_end:item_end])
        for m in _RUST_FN_RE.finditer(item_code):
            fn_name = m.group(1)
            if "test" not in fn_name.lower():
                continue
            lineno = prod_src.count("\n", 0, attr_end + m.start()) + 1
            if lineno in reported_lines:
                continue
            reported_lines.add(lineno)
            errors.append(
                _fmt(
                    f"{rel}:{lineno}",
                    f'#[cfg(not(target_os = "android"))] exposes test fn {fn_name!r} '
                    "in production code; guard with #[cfg(test)] or "
                    '#[cfg(all(test, not(target_os = "android")))]',
                )
            )


def check_source_text(rel: str, text: str, errors: list[str]) -> None:
    """Checks a single source file for M5 host-test/production intrusion violations."""
    if not is_production_source(rel):
        return
    if rel.endswith(".kt"):
        for lineno, line in enumerate(text.splitlines(), start=1):
            probe = _KT_HOST_PROBE_RE.search(line)
            if probe is not None:
                errors.append(
                    _fmt(
                        f"{rel}:{lineno}",
                        f"forbidden host-JVM / mockable_android_jar probe {probe.group(0)!r} "
                        "in production Kotlin",
                    )
                )
            hook = _TEST_HOOK_DECL_RE.search(line)
            if hook is not None:
                errors.append(
                    _fmt(
                        f"{rel}:{lineno}",
                        f"forbidden test-only hook {hook.group(0)!r} in production Kotlin",
                    )
                )
        return
    if rel.endswith(".go"):
        for lineno, line in enumerate(text.splitlines(), start=1):
            hook = _TEST_HOOK_DECL_RE.search(line)
            if hook is not None:
                errors.append(
                    _fmt(
                        f"{rel}:{lineno}",
                        f"forbidden test-only hook {hook.group(0)!r} in production Go",
                    )
                )
        return
    if rel.endswith(".rs"):
        prod_src = strip_rust_cfg_test(text)
        reported_lines: set[int] = set()
        for lineno, line in enumerate(prod_src.splitlines(), start=1):
            hook = _TEST_HOOK_DECL_RE.search(line)
            if hook is not None:
                reported_lines.add(lineno)
                errors.append(
                    _fmt(
                        f"{rel}:{lineno}",
                        f"forbidden test-only hook {hook.group(0)!r} in production Rust",
                    )
                )
        _check_rust_non_android_test_fns(rel, prod_src, reported_lines, errors)


def check_host_test_prod_intrusion(
    prod_manifest: dict[str, str],
    prod_repo_dir: Path,
    errors: list[str],
) -> None:
    """Runs M5_NO_HOST_TEST_PROD_INTRUSION across all staged production sources."""
    for staged, rel in sorted(prod_manifest.items(), key=lambda kv: kv[1]):
        if not is_production_source(rel):
            continue
        text = (prod_repo_dir / staged).read_text(encoding="utf-8")
        check_source_text(rel, text, errors)

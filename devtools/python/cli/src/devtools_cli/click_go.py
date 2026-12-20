"""Go flag-compatible Click Command/Group subclasses preserving stop-at-first-arg and single-dash long flags."""

from __future__ import annotations

from collections.abc import Sequence

import click

from .io_util import UsageError, out

GO_CONTEXT_SETTINGS: dict[str, object] = {
    "allow_interspersed_args": False,
    "help_option_names": ["-h", "--help"],
}


def _collect_option_specs(
    cmd: click.Command,
) -> tuple[dict[str, tuple[str, str | None] | None], set[str]]:
    """Return (long_name -> (true_opt, false_opt) if bool flag else None, short_chars)."""
    long_opts: dict[str, tuple[str, str | None] | None] = {"help": ("--help", None)}
    short_chars: set[str] = {"h"}
    for param in cmd.params:
        if not isinstance(param, click.Option):
            continue
        is_bool = bool(param.is_flag)
        primary_long = next((o for o in param.opts if o.startswith("--") and len(o) > 2), None)
        secondary_long = next(
            (o for o in param.secondary_opts if o.startswith("--") and len(o) > 2), None
        )
        for opt in param.opts:
            if opt.startswith("--") and len(opt) > 2:
                long_opts[opt[2:]] = (opt, secondary_long) if is_bool else None
            elif opt.startswith("-") and not opt.startswith("--") and len(opt) == 2:
                short_chars.add(opt[1])
        for opt in param.secondary_opts:
            if opt.startswith("--") and len(opt) > 2:
                long_opts[opt[2:]] = (opt, primary_long) if is_bool else None
            elif opt.startswith("-") and not opt.startswith("--") and len(opt) == 2:
                short_chars.add(opt[1])
    return long_opts, short_chars


def normalize_go_args(cmd: click.Command, args: Sequence[str]) -> list[str]:
    """Normalize Go-style single-dash long flags and `--bool=true|false` before the first positional arg or `--`.

    Examples:
      - `-device foo runsc -version` -> `--device foo runsc -version`
      - `-network=none run -detach demo` -> `--network=none run -detach demo`
      - `-detach -detach=false demo` -> `--detach --no-detach demo`
      - Stops immediately at `--` or at the first non-option positional token so guest args are untouched.
    """
    long_opts, short_chars = _collect_option_specs(cmd)
    out_args: list[str] = []
    i = 0
    n = len(args)

    while i < n:
        tok = args[i]
        if tok == "--" or not tok.startswith("-") or tok == "-":
            # First positional argument or `--`: stop normalizing options completely.
            out_args.extend(args[i:])
            return out_args

        if tok.startswith("--"):
            name_part, has_eq, val_part = tok[2:].partition("=")
        else:
            # Single-dash token (`-x` or `-flag` or `-flag=val`).
            name_part, has_eq, val_part = tok[1:].partition("=")
            if len(name_part) == 1 and name_part in short_chars:
                out_args.append(tok)
                i += 1
                continue

        bool_pair = long_opts.get(name_part)
        if has_eq and bool_pair is not None:
            true_opt, false_opt = bool_pair
            low = val_part.lower()
            if low in ("1", "t", "true"):
                out_args.append(true_opt)
            elif low in ("0", "f", "false"):
                if false_opt is not None:
                    out_args.append(false_opt)
            else:
                raise UsageError(f'invalid boolean value "{val_part}" for -{name_part}')
            i += 1
            continue

        # Treat any multi-character single-dash token as a long flag (matching Go's `flag` package)
        # so Click never splits `-detach` into `-d -e -t ...`.
        rewritten = f"--{name_part}={val_part}" if has_eq else f"--{name_part}"
        out_args.append(rewritten)
        i += 1
        if not has_eq and name_part in long_opts and long_opts[name_part] is None and i < n:
            out_args.append(args[i])
            i += 1

    return out_args


class GoBoolFlag(click.Option):
    """Boolean option supporting `--flag`, `-flag`, `--no-flag`, and `--flag=true|false` like Go flag."""

    def __init__(self, param_decls: Sequence[str], **attrs: object) -> None:
        attrs.setdefault("is_flag", True)
        attrs.setdefault("default", False)
        expanded: list[str] = []
        for decl in param_decls:
            if (
                decl.startswith("--")
                and len(decl) > 2
                and "/" not in decl
                and not decl.startswith("--no-")
            ):
                expanded.append(f"{decl}/--no-{decl[2:]}")
            else:
                expanded.append(decl)
        super().__init__(expanded, **attrs)  # type: ignore[arg-type]


class _GoFlagMixin:
    """Shared Go flag context settings and argument normalization for Click Command/Group."""

    def __init__(self, *args: object, **kwargs: object) -> None:
        ctx_settings = dict(GO_CONTEXT_SETTINGS)
        extra = kwargs.get("context_settings")
        if isinstance(extra, dict):
            ctx_settings.update(extra)
        kwargs["context_settings"] = ctx_settings
        super().__init__(*args, **kwargs)

    def parse_args(self, ctx: click.Context, args: list[str]) -> list[str]:
        assert isinstance(self, click.Command)
        return super().parse_args(ctx, normalize_go_args(self, args))  # type: ignore[misc,no-any-return]


class GoFlagCommand(_GoFlagMixin, click.Command):
    """Click Command with Go flag stop-at-first-positional and single-dash long flag compatibility."""


class GoFlagGroup(_GoFlagMixin, click.Group):
    """Click Group with Go flag stop-at-first-positional and single-dash long flag compatibility."""

    command_class = GoFlagCommand


def invoke_click(
    cmd: click.Command,
    prog_name: str,
    args: Sequence[str],
    *,
    obj: object = None,
) -> object:
    """Invoke a Click command with standalone_mode=False, mapping Click errors to UsageError."""
    try:
        result = cmd.main(args=list(args), prog_name=prog_name, obj=obj, standalone_mode=False)
    except click.UsageError as exc:
        raise UsageError(f"{prog_name}: {exc.format_message()}") from exc
    except click.exceptions.Exit as exc:
        if exc.exit_code == 0:
            return None
        raise UsageError(f"{prog_name}: exited with status {exc.exit_code}") from exc
    # Click catches Exit inside main(standalone_mode=False) and returns its integer exit_code.
    if isinstance(result, int) and not isinstance(result, bool):
        if result == 0:
            return None
        raise UsageError(f"{prog_name}: exited with status {result}")
    return result


def emit_help(cmd: click.Command, prog_name: str) -> None:
    with click.Context(cmd, info_name=prog_name) as ctx:
        out(cmd.get_help(ctx) + "\n")

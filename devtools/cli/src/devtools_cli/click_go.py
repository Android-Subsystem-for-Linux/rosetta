"""Go flag-compatible Click Command/Group subclasses preserving stop-at-first-arg and single-dash long flags."""

from __future__ import annotations

from collections.abc import Sequence
from typing import override

import click

from .io_util import UsageError, out

GO_CONTEXT_SETTINGS: dict[str, object] = {
    "allow_interspersed_args": False,
    "help_option_names": ["-h", "--help"],
}


def _collect_option_specs(cmd: click.Command) -> tuple[dict[str, bool], set[str]]:
    """Return (long_name -> is_flag, short_chars) for registered options on `cmd`."""
    long_opts: dict[str, bool] = {"help": True}
    short_chars: set[str] = {"h"}
    for param in cmd.params:
        if not isinstance(param, click.Option):
            continue
        is_bool = bool(param.is_flag)
        for opt in (*param.opts, *param.secondary_opts):
            if opt.startswith("--") and len(opt) > 2:
                long_opts[opt[2:]] = is_bool
            elif opt.startswith("-") and not opt.startswith("--") and len(opt) == 2:
                short_chars.add(opt[1])
    return long_opts, short_chars


def normalize_go_args(cmd: click.Command, args: Sequence[str]) -> list[str]:
    """Normalize Go-style single-dash long flags before the first positional arg or `--`.

    Examples:
      - `-device foo runsc -version` -> `--device foo runsc -version`
      - `-network=none run -detach demo` -> `--network=none run -detach demo`
      - `-detach=false demo` -> `--detach=false` (validated by GoBoolFlag)
      - Stops immediately at `--` or at the first non-option positional token so guest args are untouched.
    """
    long_opts, short_chars = _collect_option_specs(cmd)
    out_args: list[str] = []
    i = 0
    n = len(args)

    while i < n:
        tok = args[i]
        if tok == "--":
            out_args.extend(args[i:])
            return out_args
        if not tok.startswith("-") or tok == "-":
            # First positional argument: stop normalizing options completely.
            out_args.extend(args[i:])
            return out_args

        if tok.startswith("--"):
            name_part, has_eq, _ = tok[2:].partition("=")
            out_args.append(tok)
            i += 1
            if not has_eq and name_part in long_opts and not long_opts[name_part] and i < n:
                out_args.append(args[i])
                i += 1
            continue

        # Single-dash token (`-x` or `-flag` or `-flag=val`).
        body = tok[1:]
        name_part, has_eq, val_part = body.partition("=")
        if len(name_part) == 1 and name_part in short_chars:
            out_args.append(tok)
            i += 1
            continue

        # Treat any multi-character single-dash token as a long flag (matching Go's `flag` package)
        # so Click never splits `-detach` into `-d -e -t ...`.
        rewritten = f"--{name_part}={val_part}" if has_eq else f"--{name_part}"
        out_args.append(rewritten)
        i += 1
        if not has_eq and name_part in long_opts and not long_opts[name_part] and i < n:
            out_args.append(args[i])
            i += 1

    return out_args


class GoBoolFlag(click.Option):
    """Boolean option supporting `--flag`, `-flag`, `--flag=true`, and `--flag=false` like Go flag."""

    def __init__(self, param_decls: Sequence[str], **attrs: object) -> None:
        attrs.setdefault("is_flag", True)
        attrs.setdefault("default", False)
        super().__init__(param_decls, **attrs)  # type: ignore[arg-type]


def _rewrite_bool_equals(cmd: click.Command, args: list[str]) -> list[str]:
    """Handle Go-style `--boolflag=true|false` syntax before Click's parser rejects `=value` on flags."""
    long_opts, _ = _collect_option_specs(cmd)
    result: list[str] = []
    i = 0
    n = len(args)
    while i < n:
        tok = args[i]
        if tok == "--" or not tok.startswith("-") or tok == "-":
            result.extend(args[i:])
            return result
        if tok.startswith("--") and "=" in tok:
            name, _, raw_val = tok[2:].partition("=")
            if name in long_opts and long_opts[name]:
                low = raw_val.lower()
                if low in ("1", "t", "true"):
                    result.append(f"--{name}")
                    i += 1
                    continue
                if low in ("0", "f", "false"):
                    i += 1
                    continue
                raise UsageError(f'invalid boolean value "{raw_val}" for -{name}')
        result.append(tok)
        i += 1
        if tok.startswith("--") and "=" not in tok:
            name = tok[2:]
            if name in long_opts and not long_opts[name] and i < n:
                result.append(args[i])
                i += 1
    return result


class GoFlagCommand(click.Command):
    """Click Command with Go flag stop-at-first-positional and single-dash long flag compatibility."""

    def __init__(self, *args: object, **kwargs: object) -> None:
        ctx_settings = dict(GO_CONTEXT_SETTINGS)
        extra = kwargs.get("context_settings")
        if isinstance(extra, dict):
            ctx_settings.update(extra)
        kwargs["context_settings"] = ctx_settings
        super().__init__(*args, **kwargs)  # type: ignore[arg-type]

    @override
    def parse_args(self, ctx: click.Context, args: list[str]) -> list[str]:
        normalized = _rewrite_bool_equals(self, normalize_go_args(self, args))
        return super().parse_args(ctx, normalized)


class GoFlagGroup(click.Group):
    """Click Group with Go flag stop-at-first-positional and single-dash long flag compatibility."""

    command_class = GoFlagCommand

    def __init__(self, *args: object, **kwargs: object) -> None:
        ctx_settings = dict(GO_CONTEXT_SETTINGS)
        extra = kwargs.get("context_settings")
        if isinstance(extra, dict):
            ctx_settings.update(extra)
        kwargs["context_settings"] = ctx_settings
        super().__init__(*args, **kwargs)  # type: ignore[arg-type]

    @override
    def parse_args(self, ctx: click.Context, args: list[str]) -> list[str]:
        normalized = _rewrite_bool_equals(self, normalize_go_args(self, args))
        return super().parse_args(ctx, normalized)


def invoke_click(
    cmd: click.Command,
    prog_name: str,
    args: Sequence[str],
    *,
    obj: object = None,
) -> object:
    """Invoke a Click command with standalone_mode=False, mapping Click errors to UsageError."""
    try:
        return cmd.main(args=list(args), prog_name=prog_name, obj=obj, standalone_mode=False)
    except click.UsageError as exc:
        raise UsageError(f"{prog_name}: {exc.format_message()}") from exc
    except click.exceptions.Exit as exc:
        if exc.exit_code == 0:
            return None
        raise UsageError(f"{prog_name}: exited with status {exc.exit_code}") from exc


def emit_help(cmd: click.Command, prog_name: str) -> None:
    with click.Context(cmd, info_name=prog_name) as ctx:
        out(cmd.get_help(ctx) + "\n")

"""Click subcommand registration for CPU, GPU, graphics, and network benchmarks."""

from __future__ import annotations

import click

from .bench.cpu import CPUBENCH_RUNS, run_cpubench
from .bench.gpu import run_gpubench
from .bench.gpu_gfxbench import GFXBENCH4_DEFAULT_SCENES, GFXBENCH5_DEFAULT_SCENES
from .bench.graphics import run_graphics
from .bench.graphics_compare import GRAPHICS_DEFAULT_CTX, run_graphics_compare
from .bench.net import run_netbench
from .bench.net_parse import NETBENCH_ALL_PATHS
from .cli_common import NONNEG_INT, POS_INT, arg, opt, register_command
from .cli_types import CsvChoice


def register_bench_commands(group: click.Group) -> None:
    register_command(
        group,
        "cpubench",
        "Run public CPU benchmarks on native A64, native Box64, and shim Hosted peers.",
        run_cpubench,
        [
            opt("--driver", default="", help="hosted-probe executable for shim sides."),
            opt("--peer", "peers", multiple=True, help="LABEL=PATH of a hosted_peer; repeatable."),
            opt(
                "--side",
                "sides",
                multiple=True,
                help="native, box64, a64:LABEL, or x64:LABEL; repeatable.",
            ),
            opt(
                "--bench",
                "benchmarks",
                type=click.Choice(tuple(CPUBENCH_RUNS)),
                multiple=True,
                help="coremark, scimark2, 7zz, or speedtest1; repeatable.",
            ),
            opt("--rounds", type=POS_INT, default=3, help="Number of rounds."),
        ],
    )
    register_command(
        group,
        "graphics",
        "Run the graphics regression gate natively and in a display container.",
        run_graphics,
        [
            opt("--apk", default="", help="Install this APK before running (preserves data)."),
            opt(
                "--rounds",
                type=POS_INT,
                default=1,
                help="Rounds; odd rounds run guest first.",
            ),
            opt(
                "--frames",
                type=POS_INT,
                default=60,
                help="Frames for core/desktop-gl benchmarks.",
            ),
            opt(
                "--kms-frames",
                type=POS_INT,
                default=200,
                help="Frames for kms_scanout_* cases.",
            ),
            opt(
                "--contexts",
                type=POS_INT,
                default=GRAPHICS_DEFAULT_CTX,
                help="Concurrent independent contexts for context_capacity.",
            ),
            opt("--image", default="", help="Reuse this existing container image."),
            opt("--container", default="", help="Reuse this running display container ID."),
            opt(
                "--desktop",
                type=click.Choice(("phosh", "plasma")),
                default=None,
                help="Optional desktop audit: phosh or plasma.",
            ),
        ],
    )
    register_command(
        group,
        "graphics-compare",
        "Compare baseline and candidate graphics JSONL against regression gates; no device.",
        run_graphics_compare,
        [arg("baseline"), arg("candidate")],
        common=False,
        create_report_dir=False,
    )
    register_command(
        group,
        "gpubench",
        "Run GPU benchmarks (GFXBench 4.0, GFXBench 5.0, vkmark) natively and in container.",
        run_gpubench,
        [
            opt(
                "--suite",
                type=click.Choice(("all", "gfxbench4", "gfxbench5", "vkmark")),
                default="all",
                help="Suite: all, gfxbench4, gfxbench5, or vkmark.",
            ),
            opt(
                "--scenes",
                type=CsvChoice(GFXBENCH4_DEFAULT_SCENES, label="GFXBench 4.0 scene"),
                default=",".join(GFXBENCH4_DEFAULT_SCENES),
                help="Comma-separated GFXBench 4.0 test IDs.",
            ),
            opt(
                "--scenes5",
                type=CsvChoice(GFXBENCH5_DEFAULT_SCENES, label="GFXBench 5.0 scene"),
                default=",".join(GFXBENCH5_DEFAULT_SCENES),
                help="Comma-separated GFXBench 5.0 test IDs.",
            ),
            opt(
                "--play-time",
                "play_time_ms",
                type=NONNEG_INT,
                default=0,
                help="GFXBench 4.0/5.0 play_time override in ms (0 = official 60-64.3s).",
            ),
            opt(
                "--texture-type",
                type=click.Choice(("Auto", "ETC2", "ASTC")),
                default="Auto",
                help="GFXBench texture_type: Auto (ETC2 for 4.0, ASTC for 5.0), ETC2, or ASTC.",
            ),
            opt("--size", default="800x600", help="vkmark offscreen render resolution WxH."),
            opt(
                "--duration",
                type=POS_INT,
                default=5,
                help="vkmark per-scene duration in seconds (10 = upstream default).",
            ),
            opt(
                "--rounds",
                type=POS_INT,
                default=1,
                help="Alternating rounds (odd runs guest first).",
            ),
        ],
    )
    register_command(
        group,
        "netbench",
        "Run network benchmarks (iperf3, netperf) across native, lo, sandbox, and bridge.",
        run_netbench,
        [
            opt(
                "--paths",
                type=CsvChoice(NETBENCH_ALL_PATHS, label="netbench path", allow_all=True),
                default="all",
                help=f"Comma-separated paths: all or subset of {','.join(NETBENCH_ALL_PATHS)}.",
            ),
            opt(
                "--duration",
                type=POS_INT,
                default=5,
                help="Per-test duration in seconds.",
            ),
            opt(
                "--crr-duration",
                type=POS_INT,
                default=3,
                help="TCP_CRR duration in seconds.",
            ),
            opt(
                "--rounds",
                type=POS_INT,
                default=1,
                help="Number of rounds (median reported).",
            ),
            opt(
                "--cpu-profile/--no-cpu-profile",
                default=True,
                help="Capture per-process user/sys CPU% during TCP TX.",
            ),
        ],
    )

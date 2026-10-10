#!/usr/bin/env bash
# 本地与 CI 共用的最小 arm64 工程检查；设备 baseline 单独运行。
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"

[[ $(readlink CLAUDE.md) == AGENTS.md ]] || {
    echo "CLAUDE.md 必须指向 AGENTS.md" >&2
    exit 1
}
# 与 docs/gvisor/fork.md、tests/upstream/fetch_build.sh 的基线保持一致。
release=$(git -C third_party/gvisor rev-parse 'release-20261005.0^{}')
[[ "$release" == 97e8e896904cb364319cd9758241d3f0bd27a6f4 ]] || {
    echo "gVisor release 节点已改变" >&2
    exit 1
}
base=d1302ad8f7aa36378f4e4e459b6673b836e10ee3
[[ $(git -C third_party/gvisor merge-base HEAD "$base") == "$base" ]] || {
    echo "gVisor rosetta 分支未从固定 go 分支合并点派生" >&2
    exit 1
}

./gradlew qualityCheck :app:assembleDebug :app:assembleDebugAndroidTest

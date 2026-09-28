#!/usr/bin/env bash
# 本地与 CI 共用的最小 arm64 工程检查；设备 baseline 单独运行。
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"

[[ $(readlink CLAUDE.md) == AGENTS.md ]] || {
    echo "CLAUDE.md 必须指向 AGENTS.md" >&2
    exit 1
}
release=$(git -C third_party/gvisor rev-parse 'release-20260921.0^{}')
[[ "$release" == 26f3455a4cb9a377354c33aeac049080a077c79c ]] || {
    echo "gVisor release 节点已改变" >&2
    exit 1
}
[[ $(git -C third_party/gvisor merge-base HEAD 501da953ee3803d88004cba68c7cc85098c75dfb) == \
   501da953ee3803d88004cba68c7cc85098c75dfb ]] || {
    echo "gVisor rosetta 分支未从固定 go release 节点派生" >&2
    exit 1
}

cargo fmt --manifest-path a64shim/Cargo.toml --check
./gradlew :app:assembleDebug

#!/usr/bin/env bash
# core/pkg/sentry/platform/systrap 是上游 systrap 的 arm64 副本,只在 hosted
# 接缝处偏离上游。副本始终对应 third_party/gvisor 当前提交的同名目录
# (rosetta 补丁系列不修改该目录)。
#
#   tools/systrap-sync.sh diff            列出副本相对上游的全部偏离,供审计
#   tools/systrap-sync.sh merge OLD NEW   把上游 OLD→NEW 的变化三方合并进副本
#
# 比较前把上游导入路径换成副本的模块路径;副本里改写后的导入按 gofmt
# 重新排序,diff 中会出现少量导入行移动。amd64 文件不在副本中,不参与比较。
set -euo pipefail
export LC_ALL=C

repo=$(cd "$(dirname "$0")/.." && pwd)
gvisor="$repo/third_party/gvisor"
copy="$repo/core/pkg/sentry/platform/systrap"
tree=pkg/sentry/platform/systrap
upstream_import=gvisor.dev/gvisor/$tree
copy_import=github.com/LukeXeon/rosetta/core/$tree

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# 把某个上游提交的 systrap 目录导出到 $work/$2,并改写导入路径。
export_tree() {
    mkdir -p "$work/$2"
    git -C "$gvisor" archive "$1" "$tree" | tar -x -C "$work/$2"
    find "$work/$2/$tree" -type f -name '*.go' -print0 |
        xargs -0 sed -i.orig "s#$upstream_import#$copy_import#g"
    find "$work/$2/$tree" -name '*.orig' -delete
    find "$work/$2/$tree" \( -name '*_amd64*' -o -name '*.amd64.*' \) -delete
}

case "${1:-}" in
diff)
    export_tree HEAD upstream
    # 退出码 1 只表示存在差异。
    diff -ruN "$work/upstream/$tree" "$copy" | sed -e "s#$work/upstream/##g" -e "s#$repo/core/##g" || true
    ;;
merge)
    [[ $# -eq 3 ]] || { echo "用法: $0 merge OLD NEW" >&2; exit 2; }
    export_tree "$2" old
    export_tree "$3" new
    conflicts=0
    while IFS= read -r -d '' file; do
        relative=${file#"$work/new/$tree/"}
        ours="$copy/$relative"
        base="$work/old/$tree/$relative"
        if [[ ! -e "$ours" ]]; then
            echo "上游新增: $relative(确认是否属于 arm64 副本后手动加入)"
            continue
        fi
        [[ -e "$base" ]] || base=/dev/null
        if cmp -s "$base" "$file"; then
            continue
        fi
        if ! git merge-file -L 副本 -L "$2" -L "$3" "$ours" "$base" "$file"; then
            echo "冲突: $relative"
            conflicts=1
        else
            echo "已合并: $relative"
        fi
    done < <(find "$work/new/$tree" -type f -print0 | sort -z)
    while IFS= read -r -d '' file; do
        relative=${file#"$work/old/$tree/"}
        [[ -e "$work/new/$tree/$relative" ]] || echo "上游删除: $relative(手动处理)"
    done < <(find "$work/old/$tree" -type f -print0 | sort -z)
    exit "$conflicts"
    ;;
*)
    sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac

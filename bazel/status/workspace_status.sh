#!/usr/bin/env bash
set -euo pipefail

# Stable submodule metadata (cached unless submodule HEAD changes).
if [[ -d 3rdparty/moby/.git || -f 3rdparty/moby/.git ]]; then
  moby_tag=$(git -C 3rdparty/moby describe --tags --match 'docker-v*' --abbrev=0 2>/dev/null || echo "docker-v0.0.0")
  moby_commit=$(git -C 3rdparty/moby rev-parse --short=7 HEAD 2>/dev/null || echo "unknown")
  moby_time=$(git -C 3rdparty/moby log -1 --format=%cI 2>/dev/null || echo "1970-01-01T00:00:00Z")
  echo "STABLE_MOBY_VERSION ${moby_tag#docker-v}"
  echo "STABLE_MOBY_COMMIT ${moby_commit}"
  echo "STABLE_MOBY_BUILD_TIME ${moby_time}"
fi

if [[ -d 3rdparty/arcane/.git || -f 3rdparty/arcane/.git ]]; then
  arcane_rev=$(git -C 3rdparty/arcane rev-parse HEAD 2>/dev/null || echo "unknown")
  arcane_created=$(git -C 3rdparty/arcane log -1 --format=%cI 2>/dev/null || echo "1970-01-01T00:00:00Z")
  arcane_version=$(awk -F'"' '/^[[:space:]]*"version":/ { print $4; exit }' 3rdparty/arcane/frontend/package.json)
  echo "STABLE_ARCANE_VERSION ${arcane_version}"
  echo "STABLE_ARCANE_REVISION ${arcane_rev}"
  echo "STABLE_ARCANE_CREATED ${arcane_created}"
fi

# Volatile workspace revision (only consumed when --stamp is active so local edits do not bust caches).
devtools_rev=$(git describe --always --dirty 2>/dev/null || git rev-parse --short=7 HEAD 2>/dev/null || echo "dev")
echo "DEVTOOLS_REVISION ${devtools_rev}"

#!/usr/bin/env bash
set -euo pipefail

# Volatile workspace revision (only consumed when --stamp is active so local edits do not bust caches).
devtools_rev=$(git describe --always --dirty 2>/dev/null || git rev-parse --short=7 HEAD 2>/dev/null || echo "dev")
echo "DEVTOOLS_REVISION ${devtools_rev}"

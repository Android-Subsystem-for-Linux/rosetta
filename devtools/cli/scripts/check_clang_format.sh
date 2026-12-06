#!/bin/sh
set -eu
CLANG_FORMAT="$1"
STYLE_FILE="$2"
shift 2
exec "$CLANG_FORMAT" --style="file:$STYLE_FILE" --dry-run -Werror "$@"

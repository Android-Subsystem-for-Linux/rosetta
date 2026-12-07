#!/bin/sh
set -eu
TMPDIR="${TEST_TMPDIR:-${TMPDIR:-/tmp}}"
HOME="${TEST_TMPDIR:-${HOME:-/tmp}}"
export TMPDIR HOME
exec /bin/sh "$1"

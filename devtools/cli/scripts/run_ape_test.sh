#!/bin/sh
set -eu
TMPDIR="${TEST_TMPDIR:-${TMPDIR:-/tmp}}"
HOME="${TEST_TMPDIR:-${HOME:-/tmp}}"
POISON="${TMPDIR}/poison_pythonpath"
mkdir -p "${POISON}/devtools_cli" "${POISON}/click" "${POISON}/grpclib"
printf 'raise RuntimeError("PYTHONPATH leaked into isolated APE")\n' > "${POISON}/devtools_cli/__init__.py"
printf 'raise RuntimeError("PYTHONPATH leaked into isolated APE")\n' > "${POISON}/click/__init__.py"
printf 'raise RuntimeError("PYTHONPATH leaked into isolated APE")\n' > "${POISON}/grpclib/__init__.py"
PYTHONPATH="${POISON}"
export TMPDIR HOME PYTHONPATH
exec /bin/sh "$1"

#!/usr/bin/env bash
set -euo pipefail

qemu="$1"
rootfs_tar="$2"

work="${TEST_TMPDIR}/rootfs"
mkdir -p "${work}"
tar -xf "${rootfs_tar}" -C "${work}"

"${qemu}" \
  -L "${work}" \
  -E "PYTHONHOME=${work}/opt/python" \
  -E "PYTHONPATH=${work}/opt/site-packages" \
  -E "LD_LIBRARY_PATH=${work}/opt/python/lib:${work}/lib/aarch64-linux-gnu:${work}/lib" \
  "${work}/opt/python/bin/python3.14" \
  -c "import numpy, tritonclient.grpc, tritonclient.utils.shared_memory; print('OK', numpy.__version__)"

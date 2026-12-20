"""Streaming checkpoint statefile header reader with optional HMAC-SHA256 verification."""

from __future__ import annotations

import hashlib
import hmac
import json
import struct
from typing import BinaryIO

from .io_util import out_line

_MAGIC = b"gVisorSF"
_MAX_METADATA_BYTES = 16 * 1024 * 1024
_HMAC_BYTES = 32


def _read_exact(fp: BinaryIO, size: int, what: str) -> bytes:
    buf = bytearray()
    while len(buf) < size:
        chunk = fp.read(size - len(buf))
        if not chunk:
            raise ValueError(f"unexpected EOF reading {what}")
        buf.extend(chunk)
    return bytes(buf)


def read_statefile(file_path: str, key: str) -> dict[str, str]:
    """Stream-read only the checkpoint header (magic + uint64 len + JSON + optional HMAC)."""
    with open(file_path, "rb") as fp:
        magic = _read_exact(fp, len(_MAGIC), "magic header")
        if magic != _MAGIC:
            raise ValueError("bad magic header")

        len_buf = _read_exact(fp, 8, "metadata length")
        meta_len = struct.unpack(">Q", len_buf)[0]
        if meta_len > _MAX_METADATA_BYTES:
            raise ValueError(f"metadata length invalid, maximum size is {_MAX_METADATA_BYTES}")

        raw_metadata = _read_exact(fp, meta_len, "metadata") if meta_len > 0 else b""

        if key != "":
            stored_hmac = _read_exact(fp, _HMAC_BYTES, "metadata HMAC")
            mac = hmac.new(key.encode("utf-8"), digestmod=hashlib.sha256)
            mac.update(magic)
            mac.update(len_buf)
            mac.update(raw_metadata)
            if not hmac.compare_digest(mac.digest(), stored_hmac):
                raise ValueError("hash mismatch")

        parsed: object = json.loads(raw_metadata.decode("utf-8"))
        if not isinstance(parsed, dict):
            raise ValueError("metadata JSON is not an object")

        metadata: dict[str, str] = {}
        for entry_key, val in parsed.items():
            if not isinstance(val, str):
                raise ValueError(f'metadata value for key "{entry_key}" is not a string')
            metadata[str(entry_key)] = val
        return metadata


def inspect_statefile(file_path: str, key: str, get_key: str) -> None:
    metadata = read_statefile(file_path, key)
    if get_key != "":
        value = metadata.get(get_key)
        if value is None:
            raise ValueError(f'镜像没有元数据键 "{get_key}"')
        out_line(value)
        return
    for entry_key in sorted(metadata.keys()):
        out_line(entry_key)

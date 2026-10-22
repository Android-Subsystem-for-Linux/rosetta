"""Small helpers for ABI generator diagnostics; no repository inventory."""

import hashlib
import json


def digest(path):
    return {"sha256": hashlib.sha256(path.read_bytes()).hexdigest()}


def write(path, value):
    path.write_text(json.dumps(value, sort_keys=True, indent=2) + "\n")

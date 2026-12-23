"""OCI spec, SandboxOptions (textproto & binary), and streaming statefile unit tests."""

from __future__ import annotations

import hashlib
import hmac
import json
import os
import struct
import tempfile
import unittest

from devtools_cli.commands.runsc import parse_runsc_args
from devtools_cli.io_util import DevToolsError, UsageError
from devtools_cli.spec import (
    NETWORK_ANNOTATION,
    NETWORK_BIND_ANNOTATION,
    PORTS_ANNOTATION,
    apply_network_to_bundle_json,
    apply_sandbox_options,
    build_base_oci_spec,
    clean_posix_path,
    parse_sandbox_options_textproto,
    read_sandbox_options_file,
    validate_network_bind,
    write_spec_file,
)
from devtools_cli.statefile import read_statefile


class SpecStatefileTest(unittest.TestCase):
    def test_spec_paths_network_and_no_overwrite(self) -> None:
        self.assertEqual(clean_posix_path("/a/./b/../c"), "/a/c")
        self.assertEqual(clean_posix_path("a/../../b"), "../b")
        self.assertEqual(clean_posix_path(""), ".")

        merged = apply_network_to_bundle_json('{"annotations":{}}', "sandbox")
        self.assertEqual(json.loads(merged)["annotations"][NETWORK_ANNOTATION], "sandbox")

        with self.assertRaises(DevToolsError):
            apply_network_to_bundle_json(
                json.dumps({"annotations": {NETWORK_ANNOTATION: "none"}}), "sandbox"
            )

        for valid in (
            "wifi",
            "cellular",
            "ethernet",
            "vpn",
            "bluetooth",
            "usb",
            "iface:wlan0",
            "iface:v4-rmnet_data0",
        ):
            self.assertEqual(validate_network_bind(valid), valid)
        for bad in (
            "",
            "WIFI",
            "default",
            "iface:",
            "iface:.",
            "iface:..",
            "iface:a b",
            "iface:a/b",
            "iface:a:b",
            "iface:1234567890123456",
        ):
            with self.assertRaises(DevToolsError):
                validate_network_bind(bad)

        bound = apply_network_to_bundle_json('{"annotations":{}}', "host", "cellular")
        bound_ann = json.loads(bound)["annotations"]
        self.assertEqual(bound_ann[NETWORK_ANNOTATION], "host")
        self.assertEqual(bound_ann[NETWORK_BIND_ANNOTATION], "cellular")

        with self.assertRaises(DevToolsError):
            apply_network_to_bundle_json('{"annotations":{}}', "none", "wifi")
        with self.assertRaises(DevToolsError):
            apply_network_to_bundle_json(
                json.dumps({"annotations": {NETWORK_BIND_ANNOTATION: "wifi"}}), "", "cellular"
            )
        with self.assertRaises(DevToolsError):
            apply_network_to_bundle_json(
                json.dumps({"annotations": {NETWORK_BIND_ANNOTATION: "wifi"}}), "none", ""
            )
        with self.assertRaises(DevToolsError):
            apply_network_to_bundle_json(
                json.dumps(
                    {"annotations": {NETWORK_ANNOTATION: "none", NETWORK_BIND_ANNOTATION: "wifi"}}
                ),
                "",
                "",
            )

        do_cmd = parse_runsc_args(
            ["--network=host", "--network-bind=iface:wlan0", "do", "--root=/r", "/bin/true"],
            "",
        )
        assert do_cmd.start is not None
        do_spec = json.loads(do_cmd.start.run.container.spec_json)
        self.assertEqual(do_spec["annotations"][NETWORK_ANNOTATION], "host")
        self.assertEqual(do_spec["annotations"][NETWORK_BIND_ANNOTATION], "iface:wlan0")

        with self.assertRaises(UsageError):
            parse_runsc_args(
                ["--network=none", "--network-bind=wifi", "do", "--root=/r", "/bin/true"], ""
            )
        with self.assertRaises(UsageError):
            parse_runsc_args(["--network-bind=bad", "do", "--root=/r", "/bin/true"], "")

        with tempfile.TemporaryDirectory() as tmp:
            spec = build_base_oci_spec("/data/rootfs", "/work", ["/bin/sh"])
            write_spec_file(tmp, spec)
            with open(os.path.join(tmp, "config.json"), encoding="utf-8") as f:
                written = json.load(f)
            self.assertEqual(written["root"]["path"], "/data/rootfs")
            with self.assertRaises(DevToolsError):
                write_spec_file(tmp, spec)

    def test_sandbox_options_textproto_binary_and_unknown_rejection(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            prev_val = os.environ.get("DEVTOOLS_TEST_FWD")
            os.environ["DEVTOOLS_TEST_FWD"] = "forwarded-val"
            try:
                text_path = os.path.join(tmp, "opts.textproto")
                with open(text_path, "w", encoding="utf-8") as f:
                    f.write(
                        "\n".join(
                            [
                                'env_vars { name: "A" value: "1" }',
                                'env_vars { name: "DEVTOOLS_TEST_FWD" policy: ENV_VAR_POLICY_FORWARD }',
                                'env_vars { name: "DROP_ME" value: "tmp" }',
                                'env_vars { name: "DROP_ME" policy: ENV_VAR_POLICY_UNSET }',
                                'mounts { target: "/work" host_mount { host_path: "/data/work" options { passthrough: true } } }',
                                'mounts { target: "/ro" host_mount { host_path: "/data/ro" } }',
                                'mounts { target: "/scratch" sandbox_tmpfs_mount {} }',
                                "networking_options {",
                                "  enable_external_networking: true",
                                "  port_mappings { host_port: 8080 sandbox_port: 80 port_mapping_type: PORT_MAPPING_TYPE_TCP }",
                                "  port_mappings { host_port: 5353 sandbox_port: 53 port_mapping_type: PORT_MAPPING_TYPE_UDP }",
                                "}",
                            ]
                        )
                    )

                parsed = read_sandbox_options_file(text_path)
                spec = build_base_oci_spec("/data/rootfs", "/", ["/bin/true"])
                apply_sandbox_options(spec, parsed)
                self.assertEqual(spec["process"]["env"], ["A=1", "DEVTOOLS_TEST_FWD=forwarded-val"])
                self.assertEqual(spec["annotations"][NETWORK_ANNOTATION], "sandbox")
                self.assertEqual(
                    spec["annotations"][PORTS_ANNOTATION],
                    "127.0.0.1:8080:80/tcp,127.0.0.1:5353:53/udp",
                )

                mounts = spec["mounts"]
                work_mount = next(m for m in mounts if m["destination"] == "/work")
                ro_mount = next(m for m in mounts if m["destination"] == "/ro")
                self.assertNotIn("options", work_mount)
                self.assertEqual(ro_mount["options"], ["ro"])

                # Binary round-trip + runsc sandboxexec entrypoint
                bin_path = os.path.join(tmp, "opts.binpb")
                with open(bin_path, "wb") as f:
                    f.write(parsed.SerializeToString())
                cmd = parse_runsc_args(
                    ["sandboxexec", "--rootfs", "/data/rootfs", "--options", bin_path, "/bin/true"],
                    "",
                )
                assert cmd.start is not None
                self.assertEqual(cmd.start.WhichOneof("command"), "run")
                self.assertTrue(cmd.start.run.detach)
                self.assertTrue((cmd.retained_id or "").startswith("sandboxexec-"))

                # Reject unknown binary protobuf field (field 99, wire type 0, varint 1)
                bad_bin = os.path.join(tmp, "unknown.binpb")
                with open(bad_bin, "wb") as f:
                    f.write(bytes([0x98, 0x06, 0x01]))
                with self.assertRaises(DevToolsError):
                    read_sandbox_options_file(bad_bin)

                # Reject forbidden field (start_timeout_ms != 0)
                forbidden = parse_sandbox_options_textproto("start_timeout_ms: 100\n")
                with self.assertRaises(DevToolsError):
                    apply_sandbox_options(build_base_oci_spec("/r", "/", ["/a"]), forbidden)
            finally:
                if prev_val is None:
                    os.environ.pop("DEVTOOLS_TEST_FWD", None)
                else:
                    os.environ["DEVTOOLS_TEST_FWD"] = prev_val

    def test_statefile_streaming_header_and_hmac(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            magic = b"gVisorSF"
            meta_bytes = json.dumps({"b": "two", "a": "one"}).encode("utf-8")
            len_buf = struct.pack(">Q", len(meta_bytes))
            key = "secret-key"
            mac = hmac.new(key.encode("utf-8"), digestmod=hashlib.sha256)
            mac.update(magic)
            mac.update(len_buf)
            mac.update(meta_bytes)
            digest = mac.digest()
            trailing = bytes([0xAB]) * 4096

            img_path = os.path.join(tmp, "checkpoint.img")
            with open(img_path, "wb") as f:
                f.write(magic)
                f.write(len_buf)
                f.write(meta_bytes)
                f.write(digest)
                f.write(trailing)

            meta = read_statefile(img_path, key)
            self.assertEqual(meta["a"], "one")
            self.assertEqual(meta["b"], "two")

            with self.assertRaisesRegex(ValueError, "hash mismatch"):
                read_statefile(img_path, "wrong-key")

            bad_magic = os.path.join(tmp, "bad.img")
            with open(bad_magic, "w", encoding="utf-8") as f:
                f.write("not-a-statefile")
            with self.assertRaisesRegex(ValueError, "bad magic"):
                read_statefile(bad_magic, "")

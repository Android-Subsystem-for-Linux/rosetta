"""Dual local + lazy RBE Linux x86_64 Android SDK Bzlmod extension.

- `@android_sdk_tools` (`local = True`): symlinks the host Android SDK (`ANDROID_HOME` or `local.properties`)
  for local builds with zero extra download.
- `@android_sdk_linux_x86_64` (lazy): downloads exact `platforms;android-<api>` + Linux x86_64
  `build-tools;<ver>` from Google's `repository2-3.xml` only when `--config=rbe` selects it, locking
  URLs and SHA-1 checksums in `MODULE.bazel.lock` via Bazel 9 module facts.
"""

load(
    "//bazel/toolchains:android_versions.bzl",
    "ANDROID_BUILD_TOOLS_VERSION",
    "ANDROID_COMPILE_SDK_FULL",
    "ANDROID_NDK_VERSION",
)

_ANDROID_SDK_REPO_XML = "https://dl.google.com/android/repository/repository2-3.xml"
_ANDROID_SDK_REPO_BASE = "https://dl.google.com/android/repository/"

def _parse_properties(content):
    props = {}
    for raw in content.splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or line.startswith("!"):
            continue
        sep = line.find("=")
        if sep < 0:
            continue
        key = line[:sep].strip()
        val = line[sep + 1:].strip().replace("\\:", ":").replace("\\\\", "\\")
        props[key] = val
    return props

def _resolve_sdk_dir(rctx, ws_root):
    env_sdk = rctx.os.environ.get("ANDROID_HOME", "").strip() or rctx.os.environ.get("ANDROID_SDK_ROOT", "").strip()
    if env_sdk:
        p = rctx.path(env_sdk)
        if p.exists:
            return str(p)
    for rel in ("local.properties",):
        p = ws_root.get_child(rel)
        rctx.watch(p)
        if p.exists:
            sdk_dir = _parse_properties(rctx.read(p)).get("sdk.dir", "").strip()
            if sdk_dir and rctx.path(sdk_dir).exists:
                return str(rctx.path(sdk_dir))
    return ""

def _find_python(rctx, ws_root):
    sdk_dir = _resolve_sdk_dir(rctx, ws_root)
    if sdk_dir:
        ndk_root = rctx.path(sdk_dir).get_child("ndk").get_child(ANDROID_NDK_VERSION).get_child("toolchains/llvm/prebuilt")
        if ndk_root.exists:
            for tag in ("darwin-x86_64", "linux-x86_64", "windows-x86_64"):
                cand = ndk_root.get_child(tag).get_child("python3/bin/python3")
                if cand.exists:
                    return str(cand)
    py = rctx.which("python3") or rctx.which("python")
    if py:
        return str(py)
    fail("Unable to locate python3 to extract Linux x86_64 Android SDK for RBE.")

def _render_sdk_build(repo_name, api_level, build_tools_version):
    return """load("@rules_android//rules:rules.bzl", "android_sdk")
load("@rules_java//java:defs.bzl", "java_binary", "java_import")
load("@rules_shell//shell:sh_binary.bzl", "sh_binary")

package(default_visibility = ["//visibility:public"])

config_setting(
    name = "windows",
    constraint_values = ["@platforms//os:windows"],
)

filegroup(
    name = "build_tools_libs",
    srcs = glob(
        [
            "build-tools/{bt}/lib/**",
            "build-tools/{bt}/lib64/**",
        ],
        allow_empty = True,
    ),
)

filegroup(
    name = "android_jar",
    srcs = ["platforms/android-{api}/android.jar"],
)

filegroup(
    name = "framework_aidl",
    srcs = ["platforms/android-{api}/framework.aidl"],
)

filegroup(
    name = "libbinder_ndk_cpp_hdrs",
    srcs = glob(["platforms/android-{api}/optional/libbinder_ndk_cpp/android/*.h"]),
)

java_import(
    name = "core-for-system-modules-jar",
    jars = ["platforms/android-{api}/core-for-system-modules.jar"],
)

java_import(
    name = "org_apache_http_legacy",
    jars = ["platforms/android-{api}/optional/org.apache.http.legacy.jar"],
)

java_import(
    name = "legacy_test",
    jars = [
        "platforms/android-{api}/optional/android.test.base.jar",
        "platforms/android-{api}/optional/android.test.mock.jar",
        "platforms/android-{api}/optional/android.test.runner.jar",
    ],
    neverlink = 1,
)

java_binary(
    name = "apksigner",
    main_class = "com.android.apksigner.ApkSignerTool",
    runtime_deps = ["build-tools/{bt}/lib/apksigner.jar"],
)

java_binary(
    name = "generate_main_dex_list",
    jvm_flags = [
        "-XX:+TieredCompilation",
        "-XX:TieredStopAtLevel=1",
        "-Xms2g",
        "-Xmx4g",
    ],
    main_class = "com.android.tools.r8.GenerateMainDexList",
    runtime_deps = ["@rules_android//src/tools/java/com/google/devtools/build/android/r8"],
)

java_binary(
    name = "d8_compat_dx",
    main_class = "com.google.devtools.build.android.r8.CompatDx",
    runtime_deps = ["@rules_android//src/tools/java/com/google/devtools/build/android/r8"],
)

sh_binary(
    name = "noop_tool",
    srcs = ["noop_tool.sh"],
)

[
    sh_binary(
        name = tool + "_binary",
        srcs = [tool + "_runner.sh"],
        data = [
            ":build_tools_libs",
            "build-tools/{bt}/" + tool,
        ],
    )
    for tool in ("aapt", "aapt2", "aidl", "zipalign")
]

alias(
    name = "aapt2",
    actual = select({{
        ":windows": "build-tools/{bt}/aapt2.exe",
        "//conditions:default": ":aapt2_binary",
    }}),
)

alias(
    name = "aidl",
    actual = select({{
        ":windows": "build-tools/{bt}/aidl.exe",
        "//conditions:default": ":aidl_binary",
    }}),
)

alias(
    name = "zipalign",
    actual = select({{
        ":windows": "build-tools/{bt}/zipalign.exe",
        "//conditions:default": ":zipalign_binary",
    }}),
)

android_sdk(
    name = "sdk",
    aapt = select({{
        ":windows": "build-tools/{bt}/aapt.exe",
        "//conditions:default": ":aapt_binary",
    }}),
    aapt2 = ":aapt2",
    adb = select({{
        ":windows": "platform-tools/adb.exe",
        "//conditions:default": "platform-tools/adb",
    }}),
    aidl = ":aidl",
    android_jar = "platforms/android-{api}/android.jar",
    apksigner = ":apksigner",
    build_tools_version = "{bt}",
    dx = ":d8_compat_dx",
    framework_aidl = "platforms/android-{api}/framework.aidl",
    legacy_main_dex_list_generator = ":generate_main_dex_list",
    main_dex_classes = "mainDexClasses.rules",
    main_dex_list_creator = ":noop_tool",
    proguard = ":noop_tool",
    zipalign = ":zipalign",
)
""".format(
        repo_name = repo_name,
        api = api_level,
        bt = build_tools_version,
    )

def _write_sdk_helpers(rctx, api_level, build_tools_version):
    rctx.file("mainDexClasses.rules", "", executable = False)
    rctx.file("noop_tool.sh", "#!/usr/bin/env bash\nexit 1\n", executable = True)
    for tool in ("aapt", "aapt2", "aidl", "zipalign"):
        rctx.file(
            tool + "_runner.sh",
            """#!/usr/bin/env bash
set -euo pipefail
SELF_DIR="$(cd "$(dirname "$0")" && pwd)"
SDK=""
for cand in "${{0}}.runfiles/{repo}" "${{SELF_DIR}}" "${{PWD}}/external/{repo}" "${{PWD}}/../{repo}"; do
  if [[ -x "${{cand}}/build-tools/{bt}/{tool}" ]]; then
    SDK="${{cand}}"
    break
  fi
done
if [[ -z "${{SDK}}" ]]; then
  echo "Unable to locate Android SDK tool {tool} in repo {repo}" >&2
  exit 1
fi
LIB64="${{SDK}}/build-tools/{bt}/lib64"
if [[ -d "${{LIB64}}" ]]; then
  export LD_LIBRARY_PATH="${{LIB64}}${{LD_LIBRARY_PATH:+:${{LD_LIBRARY_PATH}}}}"
  export DYLD_LIBRARY_PATH="${{LIB64}}${{DYLD_LIBRARY_PATH:+:${{DYLD_LIBRARY_PATH}}}}"
fi
exec "${{SDK}}/build-tools/{bt}/{tool}" "$@"
""".format(repo = rctx.name, bt = build_tools_version, tool = tool),
            executable = True,
        )
    rctx.file("BUILD.bazel", _render_sdk_build(rctx.name, api_level, build_tools_version), executable = False)

def _local_android_sdk_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    sdk_dir = _resolve_sdk_dir(rctx, ws_root)
    if not sdk_dir:
        fail("Unable to locate Android SDK. Set ANDROID_HOME or sdk.dir in local.properties.")

    sdk_root = rctx.path(sdk_dir)
    api = rctx.attr.api_level
    bt = rctx.attr.build_tools_version

    plat_src = sdk_root.get_child("platforms").get_child("android-" + api)
    bt_src = sdk_root.get_child("build-tools").get_child(bt)
    if not plat_src.exists:
        fail("Android SDK platform android-{} not found under {}".format(api, sdk_dir))
    if not bt_src.exists:
        fail("Android SDK build-tools {} not found under {}".format(bt, sdk_dir))

    rctx.symlink(plat_src, "platforms/android-" + api)
    rctx.symlink(bt_src, "build-tools/" + bt)

    pt_src = sdk_root.get_child("platform-tools")
    if pt_src.exists:
        rctx.symlink(pt_src, "platform-tools")
    else:
        rctx.file("platform-tools/adb", "#!/usr/bin/env bash\nexit 1\n", executable = True)

    _write_sdk_helpers(rctx, api, bt)

def _linux_rbe_android_sdk_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    api = rctx.attr.api_level
    bt = rctx.attr.build_tools_version

    # Fast path on Linux x86_64 hosts that already have matching local SDK installed.
    sdk_dir = _resolve_sdk_dir(rctx, ws_root)
    on_linux_x64 = rctx.os.name.lower().startswith("linux") and rctx.os.arch in ("amd64", "x86_64")
    if on_linux_x64 and sdk_dir:
        plat_src = rctx.path(sdk_dir).get_child("platforms").get_child("android-" + api)
        bt_src = rctx.path(sdk_dir).get_child("build-tools").get_child(bt)
        if plat_src.exists and bt_src.exists:
            rctx.symlink(plat_src, "platforms/android-" + api)
            rctx.symlink(bt_src, "build-tools/" + bt)
            pt_src = rctx.path(sdk_dir).get_child("platform-tools")
            if pt_src.exists:
                rctx.symlink(pt_src, "platform-tools")
            else:
                rctx.file("platform-tools/adb", "#!/usr/bin/env bash\nexit 1\n", executable = True)
            _write_sdk_helpers(rctx, api, bt)
            return

    rctx.report_progress("Downloading Android platform {} and Linux build-tools {} for RBE".format(api, bt))
    rctx.download(url = rctx.attr.platform_url, output = "_platform.zip")
    rctx.download(url = rctx.attr.build_tools_url, output = "_build_tools_linux.zip")

    python = _find_python(rctx, ws_root)
    script = rctx.path(rctx.attr._extract_script)
    rctx.watch(script)
    res = rctx.execute(
        [
            python,
            str(script),
            str(rctx.path("_platform.zip")),
            rctx.attr.platform_sha1,
            str(rctx.path("platforms/android-" + api)),
            str(rctx.path("_build_tools_linux.zip")),
            rctx.attr.build_tools_sha1,
            str(rctx.path("build-tools/" + bt)),
        ],
        timeout = 300,
    )
    if res.return_code != 0:
        fail("Failed extracting Linux x86_64 Android SDK:\n{}\n{}".format(res.stdout, res.stderr))
    rctx.delete("_platform.zip")
    rctx.delete("_build_tools_linux.zip")
    # RBE builds never invoke adb; provide an executable stub to satisfy android_sdk.
    rctx.file("platform-tools/adb", "#!/usr/bin/env bash\nexit 1\n", executable = True)
    _write_sdk_helpers(rctx, api, bt)

_local_android_sdk = repository_rule(
    implementation = _local_android_sdk_impl,
    attrs = {
        "api_level": attr.string(mandatory = True),
        "build_tools_version": attr.string(mandatory = True),
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
    },
    environ = ["ANDROID_HOME", "ANDROID_SDK_ROOT"],
    local = True,
)

_linux_rbe_android_sdk = repository_rule(
    implementation = _linux_rbe_android_sdk_impl,
    attrs = {
        "api_level": attr.string(mandatory = True),
        "build_tools_version": attr.string(mandatory = True),
        "platform_url": attr.string(mandatory = True),
        "platform_sha1": attr.string(mandatory = True),
        "build_tools_url": attr.string(mandatory = True),
        "build_tools_sha1": attr.string(mandatory = True),
        "_extract_script": attr.label(default = Label("//bazel/toolchains/android_sdk:extract_linux_sdk.py")),
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
    },
    environ = ["ANDROID_HOME", "ANDROID_SDK_ROOT"],
)

def _extract_xml_tag(block, tag_prefix, end_tag):
    start = block.find(tag_prefix)
    if start < 0:
        return ""
    gt = block.find(">", start)
    if gt < 0:
        return ""
    end = block.find(end_tag, gt + 1)
    if end < 0:
        return ""
    return block[gt + 1:end].strip()

def _resolve_archive(xml_txt, pkg_path, want_host_os):
    needle = 'path="{}"'.format(pkg_path)
    pkg_start = xml_txt.find(needle)
    if pkg_start < 0:
        fail("Android SDK repository2-3.xml missing package {}".format(pkg_path))
    pkg_end = xml_txt.find("</remotePackage>", pkg_start)
    if pkg_end < 0:
        fail("Malformed remotePackage for {} in repository2-3.xml".format(pkg_path))
    pkg_block = xml_txt[pkg_start:pkg_end]
    for chunk in pkg_block.split("<archive>")[1:]:
        arch = chunk.split("</archive>")[0]
        host_os = _extract_xml_tag(arch, "<host-os", "</host-os>")
        if want_host_os and host_os != want_host_os:
            continue
        if not want_host_os and host_os:
            continue
        rel_url = _extract_xml_tag(arch, "<url", "</url>")
        sha1 = _extract_xml_tag(arch, "<checksum", "</checksum>")
        if not rel_url or not sha1:
            fail("Malformed archive for {} in repository2-3.xml".format(pkg_path))
        full_url = rel_url if rel_url.startswith("http") else (_ANDROID_SDK_REPO_BASE + rel_url)
        return {"url": full_url, "sha1": sha1.lower()}
    fail("Android SDK repository2-3.xml missing {} archive for {}".format(want_host_os or "any", pkg_path))

def _android_sdk_tools_impl(mctx):
    api = ANDROID_COMPILE_SDK_FULL
    bt = ANDROID_BUILD_TOOLS_VERSION
    fact_key = "{}:{}".format(api, bt)

    meta = mctx.facts.get(fact_key)
    if not meta:
        mctx.download(url = _ANDROID_SDK_REPO_XML, output = "_android_sdk_repo.xml")
        xml_txt = mctx.read("_android_sdk_repo.xml")
        meta = {
            "platform": _resolve_archive(xml_txt, "platforms;android-" + api, ""),
            "build_tools": _resolve_archive(xml_txt, "build-tools;" + bt, "linux"),
        }

    _local_android_sdk(
        name = "android_sdk_tools",
        api_level = api,
        build_tools_version = bt,
    )
    _linux_rbe_android_sdk(
        name = "android_sdk_linux_x86_64",
        api_level = api,
        build_tools_sha1 = meta["build_tools"]["sha1"],
        build_tools_url = meta["build_tools"]["url"],
        build_tools_version = bt,
        platform_sha1 = meta["platform"]["sha1"],
        platform_url = meta["platform"]["url"],
    )
    return mctx.extension_metadata(
        reproducible = True,
        facts = {fact_key: meta},
    )

android_sdk_tools = module_extension(
    implementation = _android_sdk_tools_impl,
)

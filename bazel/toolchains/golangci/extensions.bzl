"""Bzlmod extension provisioning the pinned golangci-lint host binary."""

_VERSION = "2.15.0"

_PLATFORMS = {
    "darwin_arm64": (
        "golangci-lint-{v}-darwin-arm64.tar.gz".format(v = _VERSION),
        "golangci-lint-{v}-darwin-arm64".format(v = _VERSION),
        "d1e409481a8ca846c4bc97e781eb5cb1bd5c23353a0b3977a1cbda1b1b6447d5",
        "golangci-lint",
    ),
    "darwin_amd64": (
        "golangci-lint-{v}-darwin-amd64.tar.gz".format(v = _VERSION),
        "golangci-lint-{v}-darwin-amd64".format(v = _VERSION),
        "767b899a28285e88ded2823d5dcc4bc5ef681173eb2d80f029a7b17ee4ece3b8",
        "golangci-lint",
    ),
    "linux_amd64": (
        "golangci-lint-{v}-linux-amd64.tar.gz".format(v = _VERSION),
        "golangci-lint-{v}-linux-amd64".format(v = _VERSION),
        "9b7fe6a6bf6334b98decf8d86b11415ea7889afdabdd1959fdce23af2a9ebcea",
        "golangci-lint",
    ),
    "linux_arm64": (
        "golangci-lint-{v}-linux-arm64.tar.gz".format(v = _VERSION),
        "golangci-lint-{v}-linux-arm64".format(v = _VERSION),
        "b4d8f17068b35ee6060cc2f69a16fb48740d706fbba81661c318649c114a6998",
        "golangci-lint",
    ),
    "windows_amd64": (
        "golangci-lint-{v}-windows-amd64.zip".format(v = _VERSION),
        "golangci-lint-{v}-windows-amd64".format(v = _VERSION),
        "cd7ea6063c95de245e17e5246e42bdc14bb221792c429dbd239ab3a6ade6ca6a",
        "golangci-lint.exe",
    ),
    "windows_arm64": (
        "golangci-lint-{v}-windows-arm64.zip".format(v = _VERSION),
        "golangci-lint-{v}-windows-arm64".format(v = _VERSION),
        "4fb8988abf186158e30af1b8a0fb3671cf2cb02bc91d7e6ce6996f4c1e922e9a",
        "golangci-lint.exe",
    ),
}

def _host_key(rctx):
    os_name = rctx.os.name.lower()
    arch = rctx.os.arch.lower()
    if "mac" in os_name or "darwin" in os_name:
        os_key = "darwin"
    elif "win" in os_name:
        os_key = "windows"
    else:
        os_key = "linux"
    if arch in ("aarch64", "arm64"):
        arch_key = "arm64"
    elif arch in ("amd64", "x86_64"):
        arch_key = "amd64"
    else:
        fail("Unsupported host architecture for golangci-lint: {}".format(arch))
    return "{}_{}".format(os_key, arch_key)

def _golangci_repo_impl(rctx):
    key = _host_key(rctx)
    archive, strip_prefix, sha256, bin_name = _PLATFORMS[key]
    url = "https://github.com/golangci/golangci-lint/releases/download/v{v}/{a}".format(
        v = _VERSION,
        a = archive,
    )
    rctx.download_and_extract(
        url = url,
        sha256 = sha256,
        stripPrefix = strip_prefix,
    )
    alias_block = "" if bin_name == "golangci-lint" else """
alias(
    name = "golangci-lint",
    actual = "{bin}",
)
""".format(bin = bin_name)
    rctx.file(
        "BUILD.bazel",
        content = """package(default_visibility = ["//visibility:public"])

exports_files(["{bin}"])
{alias_block}""".format(bin = bin_name, alias_block = alias_block),
        executable = False,
    )

_golangci_repo = repository_rule(
    implementation = _golangci_repo_impl,
    local = True,
)

def _golangci_ext_impl(mctx):
    _golangci_repo(name = "golangci_lint")
    return mctx.extension_metadata(reproducible = True)

golangci = module_extension(implementation = _golangci_ext_impl)

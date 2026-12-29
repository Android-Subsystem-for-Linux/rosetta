"""Mockable android.jar (returnDefaultValues = true) rule for hermetic JVM unit tests."""

load("@rules_java//java/common:java_info.bzl", "JavaInfo")

def _mockable_android_jar_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    out_jar = ctx.actions.declare_file(ctx.attr.name + ".jar")
    ctx.actions.run(
        mnemonic = "MockableAndroidJar",
        progress_message = "Generating mockable android.jar (returnDefaultValues=true)",
        executable = ctx.executable._mockable_jar,
        arguments = [android_sdk.android_jar.path, out_jar.path],
        inputs = [android_sdk.android_jar],
        outputs = [out_jar],
    )
    return [
        DefaultInfo(files = depset([out_jar])),
        JavaInfo(output_jar = out_jar, compile_jar = out_jar),
    ]

mockable_android_jar = rule(
    implementation = _mockable_android_jar_impl,
    attrs = {
        "_mockable_jar": attr.label(
            default = Label("//tools/lint-bridge/mockable-jar:mockable_jar"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_android//toolchains/android_sdk:toolchain_type"],
)

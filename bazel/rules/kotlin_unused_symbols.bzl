"""Whole-repository Kotlin unused-symbol analysis rule (parallel per-target indexing + aggregation)."""

load("//bazel/toolchains:android_versions.bzl", "KOTLIN_JVM_TARGET", "KOTLIN_LANGUAGE_VERSION")
load(":kotlin_analysis.bzl", "KotlinAnalysisInputsInfo")

def _kotlin_unused_symbols_test_impl(ctx):
    index_files = []
    for analysis_target in ctx.attr.analysis_targets:
        info = analysis_target[KotlinAnalysisInputsInfo]
        if not info.srcs:
            continue
        out = ctx.actions.declare_file(ctx.label.name + "_indexes/" + info.module_id + ".kindex")

        args = ctx.actions.args()
        args.use_param_file("@%s", use_always = True)
        args.set_param_file_format("multiline")
        args.add("--out", out.path)
        args.add("--language-version", KOTLIN_LANGUAGE_VERSION)
        args.add("--api-version", KOTLIN_LANGUAGE_VERSION)
        args.add("--jvm-target", KOTLIN_JVM_TARGET)
        for src in info.srcs:
            args.add("--src", src.path)
            args.add("--logical-src", src.short_path)
        args.add_all(info.classpath, before_each = "--cp")
        args.add_all(info.compiled_jars, before_each = "--compiled-jar")
        args.add_all(info.resource_jars, before_each = "--resource-jar")
        args.add_all(info.friends, before_each = "--friend")
        args.add_all(ctx.attr.extra_entry_annotations, before_each = "--entry-annotation")

        ctx.actions.run(
            mnemonic = "KotlinSymbolIndex",
            progress_message = "Indexing Kotlin symbols for %s" % analysis_target.label,
            executable = ctx.executable._indexer,
            arguments = [args],
            inputs = depset(
                direct = info.srcs,
                transitive = [info.classpath, info.compiled_jars, info.resource_jars, info.friends],
            ),
            outputs = [out],
            execution_requirements = {
                "supports-workers": "1",
                "requires-worker-protocol": "json",
                "worker-key-mnemonic": "KotlinSymbolIndex",
            },
        )
        index_files.append(out)

    runner = ctx.actions.declare_file(ctx.label.name + ".sh")
    argfile = ctx.actions.declare_file(ctx.label.name + ".args")
    arg_lines = []
    for idx in index_files:
        arg_lines.append("--index")
        arg_lines.append(idx.short_path)
    for xml in ctx.files.xml_files:
        arg_lines.append("--xml")
        arg_lines.append(xml.short_path)
    for sf in ctx.files.service_files:
        arg_lines.append("--service-file")
        arg_lines.append(sf.short_path)
    ctx.actions.write(argfile, "\n".join(arg_lines) + "\n")

    ctx.actions.write(
        runner,
        '#!/usr/bin/env bash\nset -euo pipefail\nexec "%s" "@%s"\n' % (
            ctx.executable._analyzer.short_path,
            argfile.short_path,
        ),
        is_executable = True,
    )
    runfiles = ctx.runfiles(
        files = index_files + ctx.files.xml_files + ctx.files.service_files + [argfile],
    ).merge(ctx.attr._analyzer[DefaultInfo].default_runfiles)
    return [DefaultInfo(executable = runner, runfiles = runfiles)]

_kotlin_unused_symbols_test = rule(
    implementation = _kotlin_unused_symbols_test_impl,
    test = True,
    attrs = {
        "analysis_targets": attr.label_list(mandatory = True, providers = [KotlinAnalysisInputsInfo]),
        "xml_files": attr.label_list(allow_files = [".xml"]),
        "service_files": attr.label_list(allow_files = True),
        "extra_entry_annotations": attr.string_list(default = []),
        "_indexer": attr.label(
            default = Label("//tools/lint-bridge/unused-symbols:symbol_indexer"),
            executable = True,
            cfg = "exec",
        ),
        "_analyzer": attr.label(
            default = Label("//tools/lint-bridge/unused-symbols:unused_symbols_analyzer"),
            executable = True,
            cfg = "exec",
        ),
    },
)

def kotlin_unused_symbols_test(name, exec_properties = None, **kwargs):
    """Whole-repo unused-symbol test with RBE persistent worker JSON protocol enabled."""
    merged_exec_properties = {"persistentWorkerProtocol": "json"}
    if exec_properties:
        merged_exec_properties.update(exec_properties)
    _kotlin_unused_symbols_test(
        name = name,
        exec_properties = merged_exec_properties,
        **kwargs,
    )

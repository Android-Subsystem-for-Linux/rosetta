"""Declarative Bazel rule assembling FEX-Emu ASM test suites with pinned NASM on RBE."""

def _fex_asm_corpus_impl(ctx):
    out_bin = ctx.actions.declare_file(ctx.label.name + ".bin")
    out_manifest = ctx.actions.declare_file(ctx.label.name + ".json")

    asm_files = ctx.files.asm_64_srcs + ctx.files.asm_32_srcs
    args_file = ctx.actions.declare_file(ctx.label.name + ".asm_list")
    ctx.actions.write(
        output = args_file,
        content = "\n".join([f.path for f in asm_files]) + "\n",
    )

    args = ctx.actions.args()
    args.add("--nasm", ctx.executable.nasm)
    args.add("--out-bin", out_bin)
    args.add("--out-manifest", out_manifest)
    args.add("--includes-dir-marker", ctx.file.includes_dir_marker)
    args.add("--asm-list", args_file)
    for disabled in ctx.files.disabled_lists:
        args.add("--disabled-list", disabled)

    inputs = depset(
        direct = [args_file, ctx.file.includes_dir_marker] +
                 asm_files +
                 ctx.files.includes +
                 ctx.files.disabled_lists,
    )

    ctx.actions.run(
        outputs = [out_bin, out_manifest],
        inputs = inputs,
        executable = ctx.executable._assembler,
        tools = [ctx.executable.nasm],
        arguments = [args],
        mnemonic = "FexAsmCorpus",
        progress_message = "Assembling {} FEX-Emu ASM tests with NASM".format(len(asm_files)),
    )

    return [
        DefaultInfo(files = depset([out_bin, out_manifest])),
        OutputGroupInfo(
            bin = depset([out_bin]),
            manifest = depset([out_manifest]),
        ),
    ]

fex_asm_corpus = rule(
    implementation = _fex_asm_corpus_impl,
    attrs = {
        "asm_64_srcs": attr.label_list(allow_files = [".asm"], mandatory = True),
        "asm_32_srcs": attr.label_list(allow_files = [".asm"], mandatory = True),
        "includes": attr.label_list(allow_files = [".mac"], mandatory = True),
        "includes_dir_marker": attr.label(allow_single_file = [".mac"], mandatory = True),
        "disabled_lists": attr.label_list(allow_files = True, mandatory = True),
        "nasm": attr.label(
            default = Label("@nasm_linux_x86_64//:bin/nasm"),
            allow_single_file = True,
            executable = True,
            cfg = "exec",
        ),
        "_assembler": attr.label(
            default = Label("//tests/fex_asm:assemble"),
            executable = True,
            cfg = "exec",
        ),
    },
)

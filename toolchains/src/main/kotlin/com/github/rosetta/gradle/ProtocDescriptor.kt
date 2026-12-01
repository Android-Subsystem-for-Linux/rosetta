package com.github.rosetta.gradle

import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.util.zip.ZipFile
import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputDirectory
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Optional
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

/**
 * Generates the TypeScript message classes the host CLI uses.
 *
 * `protoc-gen-ts` produces static types and `MessageType` codecs, so the runtime never parses a
 * schema. The gVisor `sandbox_options.proto` has no source file in this repository: its descriptor
 * is extracted from the generated Go file and fed back through `--descriptor_set_in`.
 */
abstract class ProtocDescriptor : DefaultTask() {
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.NAME_ONLY)
    abstract val protocExecutable: ConfigurableFileCollection

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.NAME_ONLY)
    abstract val wellKnownProtoJars: ConfigurableFileCollection

    @get:InputDirectory
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val protoRoot: DirectoryProperty

    @get:Input
    abstract val protoFiles: ListProperty<String>

    @get:InputFile
    @get:Optional
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val descriptorGoSource: RegularFileProperty

    @get:Input
    @get:Optional
    abstract val descriptorGoConst: Property<String>

    @get:Input
    @get:Optional
    abstract val descriptorProtoPath: Property<String>

    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val tsPlugin: RegularFileProperty

    @get:OutputDirectory
    abstract val tsOut: DirectoryProperty

    @get:Inject
    abstract val execOperations: ExecOperations

    @TaskAction
    fun generate() {
        val protocSource = protocExecutable.singleFile
        val protoc = File(temporaryDir, protocSource.name)
        Files.copy(protocSource.toPath(), protoc.toPath(), StandardCopyOption.REPLACE_EXISTING)
        protoc.setExecutable(true, false)

        val root = protoRoot.get().asFile
        val includeDirs = mutableListOf(root.absolutePath)
        val wktJars = wellKnownProtoJars.files
        if (wktJars.isNotEmpty()) {
            val wktDir = File(temporaryDir, "wkt")
            wktDir.deleteRecursively()
            wktDir.mkdirs()
            extractWellKnownProtos(wktJars, wktDir)
            includeDirs.add(wktDir.absolutePath)
        }

        val output = tsOut.get().asFile
        output.deleteRecursively()
        output.mkdirs()
        val args = mutableListOf(protoc.absolutePath)
        includeDirs.forEach { args.addAll(listOf("-I", it)) }

        val goSource = descriptorGoSource.orNull?.asFile
        val extraInputs = mutableListOf<String>()
        if (goSource != null) {
            val raw = extractGoStringConst(goSource, descriptorGoConst.get())
            val gvisorSet = File(temporaryDir, "gvisor_descriptor_set.pb")
            gvisorSet.writeBytes(wrapAsFileDescriptorSet(raw))
            args.add("--descriptor_set_in=${gvisorSet.absolutePath}")
            extraInputs.add(descriptorProtoPath.get())
        }
        args.add("--plugin=protoc-gen-ts=${tsPlugin.get().asFile.absolutePath}")
        args.add("--ts_out=${output.absolutePath}")
        args.addAll(protoFiles.get().map { File(root, it).absolutePath })
        args.addAll(extraInputs)

        execOperations.exec {
            // protoc-gen-ts 是 node 脚本，需要 node 在 PATH 上。
            environment("PATH", System.getenv("PATH"))
            commandLine(args)
        }
        // 生成代码不按本仓库的严格空值检查书写，只做产物，不参与类型门禁。
        output.walkTopDown().filter { it.isFile && it.name.endsWith(".ts") }.forEach { file ->
            val text = file.readText()
            if (!text.startsWith("// @ts-nocheck")) {
                file.writeText("// @ts-nocheck\n$text")
            }
        }
        if (output.listFiles().isNullOrEmpty()) {
            throw GradleException("protoc 没有产出 TypeScript：$output")
        }
    }

    private fun extractWellKnownProtos(jars: Set<File>, destination: File) {
        val rootPath = destination.canonicalFile.toPath()
        for (jar in jars) {
            ZipFile(jar).use { zip ->
                val entries = zip.entries()
                while (entries.hasMoreElements()) {
                    val entry = entries.nextElement()
                    if (entry.isDirectory || !entry.name.endsWith(".proto")) continue
                    val target = rootPath.resolve(entry.name).normalize()
                    if (!target.startsWith(rootPath)) {
                        throw GradleException("${jar.name} 包含非法路径：${entry.name}")
                    }
                    Files.createDirectories(target.parent)
                    zip.getInputStream(entry).use { input ->
                        Files.copy(input, target, StandardCopyOption.REPLACE_EXISTING)
                    }
                }
            }
        }
    }

    /** Wraps one serialized `FileDescriptorProto` as `FileDescriptorSet { file: [bytes] }`. */
    private fun wrapAsFileDescriptorSet(descriptorProto: ByteArray): ByteArray {
        val out = ByteArrayOutputStream(descriptorProto.size + 16)
        out.write(0x0A)
        var length = descriptorProto.size
        while (length >= 0x80) {
            out.write((length and 0x7F) or 0x80)
            length = length ushr 7
        }
        out.write(length)
        out.write(descriptorProto)
        return out.toByteArray()
    }

    /** Parses a Go `const <name> = "..." + "..."` byte string literal into raw bytes. */
    private fun extractGoStringConst(file: File, constName: String): ByteArray {
        val text = file.readText()
        val decl = Regex("""const\s+${Regex.escape(constName)}\s*=\s*""").find(text)
            ?: throw GradleException("${file.name} 缺少常量 $constName")
        val out = ByteArrayOutputStream()
        var i = decl.range.last + 1
        while (i < text.length) {
            while (i < text.length && text[i] in " \t\r\n+") i++
            if (i >= text.length || text[i] != '"') break
            i++
            while (i < text.length && text[i] != '"') {
                if (text[i] != '\\') {
                    out.write(text[i].toString().toByteArray(Charsets.UTF_8))
                    i++
                    continue
                }
                i++
                if (i >= text.length) throw GradleException("${file.name}: 字符串转义不完整")
                when (val esc = text[i++]) {
                    'a' -> out.write(0x07)

                    'b' -> out.write(0x08)

                    'f' -> out.write(0x0C)

                    'n' -> out.write(0x0A)

                    'r' -> out.write(0x0D)

                    't' -> out.write(0x09)

                    'v' -> out.write(0x0B)

                    '\\' -> out.write('\\'.code)

                    '"' -> out.write('"'.code)

                    'x' -> {
                        out.write(text.substring(i, i + 2).toInt(16))
                        i += 2
                    }

                    in '0'..'7' -> {
                        out.write("$esc${text[i]}${text[i + 1]}".toInt(8))
                        i += 2
                    }

                    else -> throw GradleException("${file.name}: 不支持的 Go 字符串转义 \\$esc")
                }
            }
            if (i >= text.length || text[i] != '"') {
                throw GradleException("${file.name}: 字符串字面量未闭合")
            }
            i++
            var lookahead = i
            while (lookahead < text.length && text[lookahead] in " \t\r\n") lookahead++
            if (lookahead < text.length && text[lookahead] == '+') {
                i = lookahead + 1
            } else {
                break
            }
        }
        val bytes = out.toByteArray()
        if (bytes.isEmpty()) throw GradleException("${file.name}: 常量 $constName 为空")
        return bytes
    }
}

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
 * Generates C++ protobuf sources (`*.pb.h` / `*.pb.cc`) with the pinned Maven `protoc`.
 *
 * Extracts well-known `.proto` files from [wellKnownProtoJars] when provided, and optionally
 * extracts a raw `FileDescriptorProto` Go string literal from a `.pb.go` file (such as gVisor's
 * `sandbox_options.pb.go`) for `protoc --descriptor_set_in`.
 */
abstract class ProtocCpp : DefaultTask() {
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

    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    @get:Inject
    abstract val execOperations: ExecOperations

    @TaskAction
    fun generate() {
        val out = outputDirectory.get().asFile
        out.deleteRecursively()
        out.mkdirs()

        val protocSource = protocExecutable.singleFile
        val protoc = File(temporaryDir, protocSource.name)
        Files.copy(protocSource.toPath(), protoc.toPath(), StandardCopyOption.REPLACE_EXISTING)
        protoc.setExecutable(true, false)

        val includeDirs = mutableListOf(protoRoot.get().asFile.absolutePath)
        val wktJars = wellKnownProtoJars.files
        if (wktJars.isNotEmpty()) {
            val wktDir = File(temporaryDir, "wkt")
            wktDir.deleteRecursively()
            wktDir.mkdirs()
            extractWellKnownProtos(wktJars, wktDir)
            includeDirs.add(wktDir.absolutePath)
        }

        val root = protoRoot.get().asFile
        execOperations.exec {
            commandLine(
                buildList {
                    add(protoc.absolutePath)
                    for (dir in includeDirs) {
                        add("-I")
                        add(dir)
                    }
                    add("--cpp_out=${out.absolutePath}")
                    addAll(protoFiles.get().map { File(root, it).absolutePath })
                },
            )
        }

        val goSource = descriptorGoSource.orNull?.asFile
        if (goSource != null) {
            val constName = descriptorGoConst.get()
            val protoPath = descriptorProtoPath.get()
            val rawDescriptor = extractGoStringConst(goSource, constName)
            val descriptorSet = File(temporaryDir, "descriptor_set.pb")
            descriptorSet.writeBytes(wrapAsFileDescriptorSet(rawDescriptor))
            execOperations.exec {
                commandLine(
                    protoc.absolutePath,
                    "--descriptor_set_in=${descriptorSet.absolutePath}",
                    "--cpp_out=${out.absolutePath}",
                    protoPath,
                )
            }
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
        out.write(0x0A) // field 1, wire type 2 (length-delimited)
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
            i++ // skip opening '"'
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
                        val value = text.substring(i, i + 2).toInt(16)
                        out.write(value)
                        i += 2
                    }

                    in '0'..'7' -> {
                        val oct = "$esc${text[i]}${text[i + 1]}"
                        out.write(oct.toInt(8))
                        i += 2
                    }

                    else -> throw GradleException("${file.name}: 不支持的 Go 字符串转义 \\$esc")
                }
            }
            if (i >= text.length || text[i] != '"') {
                throw GradleException("${file.name}: 字符串字面量未闭合")
            }
            i++ // skip closing '"'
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

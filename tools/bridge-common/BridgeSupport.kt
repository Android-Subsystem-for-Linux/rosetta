package buildtools.common

import java.io.BufferedOutputStream
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.time.LocalDateTime
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

/**
 * Shared argument-file expansion and deterministic ZIP helpers for JVM build bridges.
 */
object BridgeSupport {
    val FIXED_ZIP_TIME: LocalDateTime = LocalDateTime.of(1980, 1, 1, 0, 0, 0)

    fun expandArgs(rawArgs: Array<String>): List<String> = expandArgs(rawArgs.asIterable())

    fun expandArgs(rawArgs: Iterable<String>): List<String> = buildList {
        for (arg in rawArgs) {
            if (arg.startsWith("@")) {
                Files.readAllLines(Path.of(arg.substring(1)), StandardCharsets.UTF_8)
                    .map { it.trim() }
                    .filter { it.isNotEmpty() }
                    .forEach(::add)
            } else {
                add(arg)
            }
        }
    }

    fun zipDeterministic(dir: Path, outZip: Path, header: ((String) -> String)? = null) {
        Files.createDirectories(outZip.toAbsolutePath().parent)
        val files = Files.walk(dir).use { stream ->
            stream.filter(Files::isRegularFile)
                .sorted(compareBy { dir.relativize(it).toString().replace('\\', '/') })
                .toList()
        }
        ZipOutputStream(BufferedOutputStream(FileOutputStream(outZip.toFile()))).use { zos ->
            for (f in files) {
                val rel = dir.relativize(f).toString().replace('\\', '/')
                zos.putNextEntry(ZipEntry(rel).apply { timeLocal = FIXED_ZIP_TIME })
                if (header != null) zos.write(header(rel).toByteArray())
                zos.write(Files.readAllBytes(f))
                zos.closeEntry()
            }
        }
    }
}

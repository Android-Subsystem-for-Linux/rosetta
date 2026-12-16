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
    private val UTF8_BOM = byteArrayOf(0xEF.toByte(), 0xBB.toByte(), 0xBF.toByte())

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
        ZipOutputStream(
            BufferedOutputStream(FileOutputStream(outZip.toFile())),
            StandardCharsets.UTF_8,
        ).use { zos ->
            for (f in files) {
                val rel = dir.relativize(f).toString().replace('\\', '/')
                zos.putNextEntry(ZipEntry(rel).apply { timeLocal = FIXED_ZIP_TIME })
                val raw = Files.readAllBytes(f)
                val prefix = header?.invoke(rel).orEmpty()
                if (prefix.isNotEmpty()) {
                    val offset = if (hasUtf8Bom(raw)) UTF8_BOM.size else 0
                    zos.write(prefix.toByteArray(StandardCharsets.UTF_8))
                    zos.write(raw, offset, raw.size - offset)
                } else {
                    zos.write(raw)
                }
                zos.closeEntry()
            }
        }
    }

    private fun hasUtf8Bom(bytes: ByteArray): Boolean = bytes.size >= UTF8_BOM.size &&
        bytes[0] == UTF8_BOM[0] &&
        bytes[1] == UTF8_BOM[1] &&
        bytes[2] == UTF8_BOM[2]
}

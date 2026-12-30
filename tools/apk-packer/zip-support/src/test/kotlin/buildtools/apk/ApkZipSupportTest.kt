package buildtools.apk

import buildtools.common.ArgParser
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.util.TreeMap
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class ApkZipSupportTest {
    @get:Rule
    val tempFolder = TemporaryFolder()

    @Test
    fun requireValidSplitNameAcceptsIdentifiersAndRejectsBaseOrBadChars() {
        ApkZipSupport.requireValidSplitName("graphics", "--split-name")
        ApkZipSupport.requireValidSplitName("split_2", "--split-name")

        for (invalid in listOf("", "base", "2bad", "bad-name", "bad/name")) {
            val err = runCatching {
                ApkZipSupport.requireValidSplitName(invalid, "--split-name")
            }.exceptionOrNull()
            assertTrue(
                "Expected IllegalArgumentException for '$invalid'",
                err is IllegalArgumentException,
            )
        }
    }

    @Test
    fun parseSigningConfigUsesDefaultsAndExplicitOverrides() {
        val keystore = tempFolder.newFile("debug.keystore").toPath()
        val defaults = ApkZipSupport.parseSigningConfig(
            ArgParser.parse(arrayOf("--keystore", keystore.toString())),
        )
        assertEquals(keystore.toAbsolutePath().normalize(), defaults.keystore)
        assertEquals(ApkZipSupport.DEFAULT_STORE_PASS, defaults.storePass)
        assertEquals(ApkZipSupport.DEFAULT_KEY_ALIAS, defaults.keyAlias)
        assertEquals(ApkZipSupport.DEFAULT_KEY_PASS, defaults.keyPass)
        assertEquals(29, defaults.minSdk)

        val custom = ApkZipSupport.parseSigningConfig(
            ArgParser.parse(
                arrayOf(
                    "--keystore",
                    keystore.toString(),
                    "--store-pass",
                    "storepw",
                    "--key-alias",
                    "mykey",
                    "--key-pass",
                    "keypw",
                    "--min-sdk",
                    "31",
                ),
            ),
        )
        assertEquals("storepw", custom.storePass)
        assertEquals("mykey", custom.keyAlias)
        assertEquals("keypw", custom.keyPass)
        assertEquals(31, custom.minSdk)
    }

    @Test
    fun addServiceLinesDeduplicatesAndIgnoresComments() {
        val services = TreeMap<String, MutableSet<String>>()
        ApkZipSupport.addServiceLines(
            services,
            "com.example.Spi",
            "# header\n  com.example.ImplA  \n\ncom.example.ImplB # inline\ncom.example.ImplA\n"
                .toByteArray(StandardCharsets.UTF_8),
        )
        assertEquals(
            setOf("com.example.ImplA", "com.example.ImplB"),
            services["com.example.Spi"],
        )
    }

    @Test
    fun ingestDexZipExtractsOnlyDexEntriesAsStored() {
        val dexZip = tempFolder.newFile("dex.zip").toPath()
        ZipOutputStream(dexZip.toFile().outputStream()).use { zos ->
            zos.putNextEntry(ZipEntry("classes.dex"))
            zos.write(byteArrayOf(1, 2, 3))
            zos.closeEntry()
            zos.putNextEntry(ZipEntry("classes2.dex"))
            zos.write(byteArrayOf(4, 5))
            zos.closeEntry()
            zos.putNextEntry(ZipEntry("ignored.txt"))
            zos.write(byteArrayOf(9))
            zos.closeEntry()
        }

        val entries = TreeMap<String, ApkZipSupport.EntryData>()
        ApkZipSupport.ingestDexZip(dexZip, entries)
        assertEquals(setOf("classes.dex", "classes2.dex"), entries.keys)
        assertTrue(entries.getValue("classes.dex").stored)
        assertArrayEquals(byteArrayOf(4, 5), entries.getValue("classes2.dex").bytes)
    }

    @Test
    fun writeDeterministicZipProducesIdenticalBytesAndExpectedMethods() {
        val entries = TreeMap<String, ApkZipSupport.EntryData>()
        entries["assets/stored.bin"] = ApkZipSupport.EntryData(byteArrayOf(7, 8, 9), stored = true)
        entries["assets/text.txt"] = ApkZipSupport.EntryData(
            "hello-zip-".repeat(20).toByteArray(StandardCharsets.UTF_8),
            stored = false,
        )

        val out1 = tempFolder.root.toPath().resolve("a.zip")
        val out2 = tempFolder.root.toPath().resolve("b.zip")
        ApkZipSupport.writeDeterministicZip(entries, out1)
        ApkZipSupport.writeDeterministicZip(entries, out2)
        assertArrayEquals(Files.readAllBytes(out1), Files.readAllBytes(out2))

        ZipFile(out1.toFile()).use { zf ->
            assertEquals(ZipEntry.STORED, zf.getEntry("assets/stored.bin").method)
            assertEquals(ZipEntry.DEFLATED, zf.getEntry("assets/text.txt").method)
        }
    }

    @Test
    fun isJavaResourcePathMatchesRulesAndroidResourceExtractor() {
        assertTrue(
            ApkZipSupport.isJavaResourcePath("kotlin/collections/collections.kotlin_builtins"),
        )
        assertTrue(ApkZipSupport.isJavaResourcePath("META-INF/services/com.example.Spi"))
        assertTrue(
            ApkZipSupport.isJavaResourcePath("okhttp3/internal/publicsuffix/publicsuffixes.gz"),
        )
        assertFalse(ApkZipSupport.isJavaResourcePath("com/example/Foo.class"))
        assertFalse(ApkZipSupport.isJavaResourcePath("META-INF/MANIFEST.MF"))
        assertFalse(ApkZipSupport.isJavaResourcePath("META-INF/com.example.version"))
        assertFalse(ApkZipSupport.isJavaResourcePath("com/example/package.html"))
        assertFalse(ApkZipSupport.isJavaResourcePath("com/example/.hidden"))
        assertFalse(ApkZipSupport.isJavaResourcePath("com/example/Foo.java"))
    }

    @Test
    fun extractAndReadAarNativeLibsHandlesJniPrefixAndAbiFilters() {
        val aarZip = tempFolder.newFile("aar_native.zip").toPath()
        ZipOutputStream(aarZip.toFile().outputStream()).use { zos ->
            zos.putNextEntry(ZipEntry("jni/arm64-v8a/libjnidispatch.so"))
            zos.write(byteArrayOf(1, 2, 3))
            zos.closeEntry()
            zos.putNextEntry(ZipEntry("jni/x86_64/libjnidispatch.so"))
            zos.write(byteArrayOf(4, 5, 6))
            zos.closeEntry()
        }

        val abiFilters = setOf("arm64-v8a")
        assertEquals(
            setOf("lib/arm64-v8a/libjnidispatch.so"),
            ApkZipSupport.readAarNativeLibEntries(listOf(aarZip), abiFilters),
        )
        val entries = TreeMap<String, ApkZipSupport.EntryData>()
        ApkZipSupport.extractAarNativeLibs(listOf(aarZip), abiFilters, emptySet(), entries)
        assertEquals(setOf("lib/arm64-v8a/libjnidispatch.so"), entries.keys)
        assertTrue(entries.getValue("lib/arm64-v8a/libjnidispatch.so").stored)
        assertArrayEquals(
            byteArrayOf(1, 2, 3),
            entries.getValue("lib/arm64-v8a/libjnidispatch.so").bytes,
        )
    }
}

package buildtools.apk

import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
import java.io.BufferedOutputStream
import java.io.ByteArrayOutputStream
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.TreeMap
import java.util.zip.CRC32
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

    @Test
    fun resignApkReplacesDebugSignatureAndPreserves16KbSoAlignment() {
        val debugKs = generatePkcs12Keystore("debug.p12", "androiddebugkey", "debugpass")
        val releaseKs = generatePkcs12Keystore("release.p12", "rosetta", "releasepass")
        val debugMat = BridgeSupport.loadSigningKey(
            debugKs,
            "debugpass",
            "androiddebugkey",
            "debugpass",
        )
        val releaseMat = BridgeSupport.loadSigningKey(
            releaseKs,
            "releasepass",
            "rosetta",
            "releasepass",
        )
        val debugSha = ApkResignerMain.certSha256Hex(debugMat.certificates.first())
        val releaseSha = ApkResignerMain.certSha256Hex(releaseMat.certificates.first())
        assertFalse("Keystores must have distinct certs", debugSha == releaseSha)

        val alignedUnsigned = tempFolder.root.toPath().resolve("aligned.apk")
        write16KbAlignedSyntheticApk(alignedUnsigned)
        val debugSigned = tempFolder.root.toPath().resolve("debug-signed.apk")
        ApkZipSupport.signApk(
            alignedUnsigned,
            debugSigned,
            ApkZipSupport.SigningConfig(
                keystore = debugKs,
                storePass = "debugpass",
                keyAlias = "androiddebugkey",
                keyPass = "debugpass",
                minSdk = 29,
            ),
        )
        ApkResignerMain.verifyApk(debugSigned, minSdk = 29, expectedCertSha256 = debugSha)

        val releaseSigned = tempFolder.root.toPath().resolve("release-signed.apk")
        ApkResignerMain.main(
            arrayOf(
                "--keystore",
                releaseKs.toString(),
                "--key-alias",
                "rosetta",
                "--store-pass",
                "releasepass",
                "--key-pass",
                "releasepass",
                "--min-sdk",
                "29",
                "--apk",
                "$debugSigned=$releaseSigned",
            ),
        )

        ApkResignerMain.verifyApk(releaseSigned, minSdk = 29, expectedCertSha256 = releaseSha)
        val wrongCertErr = runCatching {
            ApkResignerMain.verifyApk(releaseSigned, minSdk = 29, expectedCertSha256 = debugSha)
        }.exceptionOrNull()
        assertTrue(
            "Expected cert mismatch when verifying against debug cert",
            wrongCertErr is IllegalStateException,
        )
    }

    @Test
    fun resignAabStripsOldDebugSignerAndVerifiesSingleReleaseCert() {
        val debugKs = generatePkcs12Keystore("aab-debug.p12", "androiddebugkey", "debugpass")
        val releaseKs = generatePkcs12Keystore("aab-release.p12", "rosetta", "releasepass")
        val debugMat = BridgeSupport.loadSigningKey(
            debugKs,
            "debugpass",
            "androiddebugkey",
            "debugpass",
        )
        val releaseMat = BridgeSupport.loadSigningKey(
            releaseKs,
            "releasepass",
            "rosetta",
            "releasepass",
        )
        val debugSha = ApkResignerMain.certSha256Hex(debugMat.certificates.first())
        val releaseSha = ApkResignerMain.certSha256Hex(releaseMat.certificates.first())

        val unsignedAab = tempFolder.root.toPath().resolve("unsigned.aab")
        val entries = TreeMap<String, ApkZipSupport.EntryData>()
        entries["BundleConfig.pb"] = ApkZipSupport.EntryData(byteArrayOf(1, 2, 3), stored = false)
        entries["base/manifest/AndroidManifest.xml"] = ApkZipSupport.EntryData(
            minimalBinaryManifest(),
            stored = false,
        )
        entries["base/dex/classes.dex"] = ApkZipSupport.EntryData(
            "dex\n039\u0000payload".toByteArray(StandardCharsets.UTF_8),
            stored = false,
        )
        ApkZipSupport.writeDeterministicZip(entries, unsignedAab)

        val debugAab = tempFolder.root.toPath().resolve("debug.aab")
        ApkResignerMain.reSignAab(
            unsignedAab,
            debugAab,
            "androiddebugkey",
            debugMat,
            minSdk = 29,
            expectedCertSha256 = debugSha,
        )
        val releaseAab = tempFolder.root.toPath().resolve("release.aab")
        ApkResignerMain.main(
            arrayOf(
                "--keystore",
                releaseKs.toString(),
                "--key-alias",
                "rosetta",
                "--store-pass",
                "releasepass",
                "--min-sdk",
                "29",
                "--aab",
                "$debugAab=$releaseAab",
            ),
        )

        ApkResignerMain.verifyAab(releaseAab, expectedCertSha256 = releaseSha)
        val wrongCertErr = runCatching {
            ApkResignerMain.verifyAab(releaseAab, expectedCertSha256 = debugSha)
        }.exceptionOrNull()
        assertTrue(
            "Expected cert mismatch when verifying AAB against debug cert",
            wrongCertErr is IllegalStateException,
        )
        ZipFile(releaseAab.toFile()).use { zf ->
            val metaInf = zf.entries().asSequence()
                .map { it.name }
                .filter { it.startsWith("META-INF/") }
                .toSet()
            assertEquals(
                setOf("META-INF/MANIFEST.MF", "META-INF/ROSETTA.SF", "META-INF/ROSETTA.RSA"),
                metaInf,
            )
        }
    }

    @Test
    fun resignCliRejectsMissingEnvPasswordAndConflictingFlags() {
        val ks = tempFolder.newFile("dummy.p12").toPath()
        val inApk = tempFolder.newFile("in.apk").toPath()
        val outApk = tempFolder.root.toPath().resolve("out.apk")

        val missingEnv = runCatching {
            ApkResignerMain.main(
                arrayOf(
                    "--keystore",
                    ks.toString(),
                    "--key-alias",
                    "rosetta",
                    "--store-pass-env",
                    "ROSETTA_NONEXISTENT_SIGNING_SECRET_FOR_UNIT_TEST",
                    "--apk",
                    "$inApk=$outApk",
                ),
            )
        }.exceptionOrNull()
        assertTrue(missingEnv is IllegalArgumentException)

        val bothFlags = runCatching {
            ApkResignerMain.main(
                arrayOf(
                    "--keystore",
                    ks.toString(),
                    "--key-alias",
                    "rosetta",
                    "--store-pass",
                    "pw",
                    "--store-pass-env",
                    "PATH",
                    "--apk",
                    "$inApk=$outApk",
                ),
            )
        }.exceptionOrNull()
        assertTrue(bothFlags is IllegalArgumentException)
    }

    private fun generatePkcs12Keystore(filename: String, alias: String, password: String): Path {
        val out = tempFolder.root.toPath().resolve(filename)
        val keytool = Path.of(System.getProperty("java.home"), "bin", "keytool").toString()
        BridgeSupport.runProcessChecked(
            "keytool -genkeypair ($alias)",
            keytool,
            "-genkeypair",
            "-storetype",
            "PKCS12",
            "-keystore",
            out.toString(),
            "-storepass",
            password,
            "-keypass",
            password,
            "-alias",
            alias,
            "-keyalg",
            "RSA",
            "-keysize",
            "2048",
            "-validity",
            "30",
            "-dname",
            "CN=$alias,O=Test",
        )
        return out
    }

    private fun write16KbAlignedSyntheticApk(outApk: Path) {
        val manifest = minimalBinaryManifest()
        val dex = "dex\n039\u0000synthetic".toByteArray(StandardCharsets.UTF_8)
        val so = ByteArray(64) { idx -> (idx and 0xFF).toByte() }
        val manifestName = "AndroidManifest.xml"
        val dexName = "classes.dex"
        val soName = "lib/arm64-v8a/libsample.so"

        ZipOutputStream(
            BufferedOutputStream(FileOutputStream(outApk.toFile())),
            StandardCharsets.UTF_8,
        ).use { zos ->
            var offset = 0L
            offset += writeAlignedStoredEntry(zos, manifestName, manifest, align = 4L, offset)
            offset += writeAlignedStoredEntry(zos, dexName, dex, align = 4L, offset)
            writeAlignedStoredEntry(zos, soName, so, align = 16384L, offset)
        }
    }

    private fun writeAlignedStoredEntry(
        zos: ZipOutputStream,
        name: String,
        bytes: ByteArray,
        align: Long,
        currentOffset: Long,
    ): Long {
        val baseHeaderLen = 30L + name.toByteArray(StandardCharsets.UTF_8).size
        val rem = (currentOffset + baseHeaderLen) % align
        val padLen = if (rem == 0L) 0 else (align - rem).toInt()
        val entry = ZipEntry(name).apply {
            method = ZipEntry.STORED
            size = bytes.size.toLong()
            compressedSize = bytes.size.toLong()
            crc = CRC32().apply { update(bytes) }.value
            if (padLen > 0) extra = ByteArray(padLen)
        }
        zos.putNextEntry(entry)
        zos.write(bytes)
        zos.closeEntry()
        return baseHeaderLen + padLen + bytes.size.toLong()
    }

    /** Minimal valid Android binary XML (`<manifest/>`) accepted by `ApkVerifier`. */
    private fun minimalBinaryManifest(): ByteArray {
        val strData = byteArrayOf(8, 8) +
            "manifest".toByteArray(StandardCharsets.UTF_8) +
            byteArrayOf(0, 0)
        val stringPoolSize = 28 + 4 + strData.size
        val startElemSize = 36
        val endElemSize = 24
        val totalSize = 8 + stringPoolSize + startElemSize + endElemSize

        val out = ByteArrayOutputStream(totalSize)
        val buf = ByteBuffer.allocate(totalSize).order(ByteOrder.LITTLE_ENDIAN)
        buf.putShort(0x0003).putShort(0x0008).putInt(totalSize)
        buf.putShort(0x0001).putShort(0x001C).putInt(stringPoolSize)
        buf.putInt(1).putInt(0).putInt(0x00000100).putInt(28 + 4).putInt(0)
        buf.putInt(0)
        buf.put(strData)
        buf.putShort(0x0102).putShort(0x0010).putInt(startElemSize)
        buf.putInt(1).putInt(-1).putInt(-1).putInt(0)
        buf.putShort(0x0014).putShort(0x0014).putShort(0).putShort(0).putShort(0).putShort(0)
        buf.putShort(0x0103).putShort(0x0010).putInt(endElemSize)
        buf.putInt(1).putInt(-1).putInt(-1).putInt(0)
        out.write(buf.array())
        return out.toByteArray()
    }
}

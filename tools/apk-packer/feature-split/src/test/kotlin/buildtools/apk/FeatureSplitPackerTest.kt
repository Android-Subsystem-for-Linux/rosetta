package buildtools.apk

import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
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

class FeatureSplitPackerTest {
    @get:Rule
    val tempFolder = TemporaryFolder()

    @Test
    fun parseBaseApkMetadataExtractsPackageAndVersions() {
        val badging = """
            package: name='com.example.demo' versionCode='42' versionName='2.3.4' platformBuildVersionName='15'
            sdkVersion:'29'
        """.trimIndent()
        val meta = FeatureSplitPackerMain.parseBaseApkMetadata(badging)
        assertEquals("com.example.demo", meta.packageName)
        assertEquals("42", meta.versionCode)
        assertEquals("2.3.4", meta.versionName)
    }

    @Test
    fun buildFeatureManifestIncludesDistModuleAndComponents() {
        val xml = FeatureSplitPackerMain.buildFeatureManifestXml(
            meta = FeatureSplitPackerMain.BaseApkMetadata("com.example.demo", "7", "1.2"),
            splitName = "smoke",
            minSdk = 29,
            targetSdk = 37,
            titleResource = "@string/feature_smoke_title",
            hasCode = true,
            componentsXml = listOf(
                """<activity android:name="com.example.demo.SmokeActivity" />""",
                """<provider android:name="com.example.demo.SmokeProvider" """ +
                    """android:authorities="${'$'}{applicationId}.smoke" """ +
                    """android:exported="false" />""",
            ).joinToString("\n"),
        )
        assertTrue(xml.contains("""package="com.example.demo""""))
        assertTrue(xml.contains("""split="smoke""""))
        assertTrue(xml.contains("""android:isFeatureSplit="true""""))
        assertTrue(xml.contains("""android:versionCode="7""""))
        assertTrue(xml.contains("""android:versionName="1.2""""))
        assertTrue(xml.contains("""dist:title="@string/feature_smoke_title""""))
        assertTrue(xml.contains("""<dist:on-demand />"""))
        assertTrue(xml.contains("""<application android:hasCode="true">"""))
        assertTrue(xml.contains("""SmokeActivity"""))
        assertTrue(xml.contains("""android:authorities="com.example.demo.smoke""""))
        assertFalse(xml.contains("\${applicationId}"))
    }

    @Test
    fun parseResourcePackageIdValidatesFeatureSplitRange() {
        assertEquals(0x80, FeatureSplitResources.parsePackageId("0x80"))
        assertEquals(0xfe, FeatureSplitResources.parsePackageId("0xFE"))
        assertTrue(
            runCatching { FeatureSplitResources.parsePackageId("0x7f") }
                .exceptionOrNull() is IllegalArgumentException,
        )
        assertTrue(
            runCatching { FeatureSplitResources.parsePackageId("0xff") }
                .exceptionOrNull() is IllegalArgumentException,
        )
    }

    @Test
    fun assertNoClassOverlapRejectsDuplicateClassAndIgnoresMetaInf() {
        val baseJar = writeJar(
            "base.jar",
            mapOf(
                "com/example/Base.class" to byteArrayOf(1),
                "META-INF/versions/9/module-info.class" to byteArrayOf(2),
            ),
        )
        val cleanFeatureJar = writeJar(
            "feature_clean.jar",
            mapOf(
                "com/example/Feature.class" to byteArrayOf(3),
                "META-INF/versions/9/module-info.class" to byteArrayOf(4),
            ),
        )
        val scan = FeatureSplitPackerMain.assertNoClassOverlap(
            splitName = "clean",
            baseJars = listOf(baseJar),
            featureJars = listOf(cleanFeatureJar),
        )
        assertEquals(1, scan.classCount)
        assertEquals(listOf(cleanFeatureJar), scan.programJarsWithClasses)

        val overlappingJar = writeJar(
            "feature_dup.jar",
            mapOf("com/example/Base.class" to byteArrayOf(9)),
        )
        val failure = runCatching {
            FeatureSplitPackerMain.assertNoClassOverlap(
                splitName = "dup",
                baseJars = listOf(baseJar),
                featureJars = listOf(overlappingJar),
            )
        }.exceptionOrNull()
        assertTrue(failure is IllegalStateException)
        assertTrue(failure?.message.orEmpty().contains("com/example/Base.class"))
    }

    @Test
    fun collectRelocatedServicesDeduplicatesSortsAndRelocates() {
        val jar1 = writeJar(
            "spi1.jar",
            mapOf(
                "META-INF/services/com.example.Contract" to
                    "# comment\ncom.example.ImplB\ncom.example.ImplA\n"
                        .toByteArray(StandardCharsets.UTF_8),
            ),
        )
        val jar2 = writeJar(
            "spi2.jar",
            mapOf(
                "META-INF/services/com.example.Contract" to
                    "  com.example.ImplA  \ncom.example.ImplC\n"
                        .toByteArray(StandardCharsets.UTF_8),
            ),
        )
        val relocated = FeatureSplitPackerMain.collectRelocatedServices(
            featureJars = listOf(jar1, jar2),
            spiAssetPrefix = "custom-services",
            splitName = "demo",
        )
        assertEquals(setOf("assets/custom-services/demo/com.example.Contract"), relocated.keys)
        val content = relocated.getValue("assets/custom-services/demo/com.example.Contract")
            .toString(StandardCharsets.UTF_8)
        assertEquals("com.example.ImplA\ncom.example.ImplB\ncom.example.ImplC\n", content)
    }

    @Test
    fun extractAarNativeLibsFiltersAbiAndRejectsBaseCollision() {
        val aarZip = writeJar(
            "aar_libs.zip",
            mapOf(
                "lib/arm64-v8a/libfeature.so" to byteArrayOf(1, 2, 3),
                "lib/armeabi-v7a/libfeature.so" to byteArrayOf(4, 5, 6),
            ),
        )
        val entries = TreeMap<String, ApkZipSupport.EntryData>()
        FeatureSplitPackerMain.extractAarNativeLibs(
            aarZips = listOf(aarZip),
            abiFilters = setOf("arm64-v8a"),
            baseLibEntries = setOf("lib/arm64-v8a/libbase.so"),
            entries = entries,
        )
        assertTrue("lib/arm64-v8a/libfeature.so" in entries)
        assertFalse("lib/armeabi-v7a/libfeature.so" in entries)
        assertArrayEquals(
            byteArrayOf(1, 2, 3),
            entries.getValue("lib/arm64-v8a/libfeature.so").bytes,
        )

        val clash = runCatching {
            FeatureSplitPackerMain.extractAarNativeLibs(
                aarZips = listOf(aarZip),
                abiFilters = setOf("arm64-v8a"),
                baseLibEntries = setOf("lib/arm64-v8a/libfeature.so"),
                entries = TreeMap(),
            )
        }.exceptionOrNull()
        assertTrue(clash is IllegalStateException)
    }

    @Test
    fun ingestAssetsHandlesStoredAndCompressedDirsAndWritesZipMethods() {
        val storedDir = tempFolder.newFolder("stored").toPath()
        Files.write(storedDir.resolve("blob.bin"), byteArrayOf(1, 2, 3, 4))
        val compressedDir = tempFolder.newFolder("compressed").toPath()
        val sub = Files.createDirectories(compressedDir.resolve("sub"))
        Files.writeString(sub.resolve("index.html"), "<html>".repeat(32), StandardCharsets.UTF_8)
        Files.write(sub.resolve("empty.txt"), ByteArray(0))

        val entries = TreeMap<String, ApkZipSupport.EntryData>()
        ApkZipSupport.ingestAssets(
            storedAssets = emptyMap(),
            compressedAssets = emptyMap(),
            storedAssetDirs = listOf("raw" to storedDir),
            compressedAssetDirs = listOf("webui" to compressedDir),
            entries = entries,
        )

        assertTrue(entries.getValue("assets/raw/blob.bin").stored)
        assertFalse(entries.getValue("assets/webui/sub/index.html").stored)
        assertFalse(entries.getValue("assets/webui/sub/empty.txt").stored)

        val outZip = tempFolder.root.toPath().resolve("assets.zip")
        ApkZipSupport.writeDeterministicZip(entries, outZip)
        ZipFile(outZip.toFile()).use { zf ->
            assertEquals(ZipEntry.STORED, zf.getEntry("assets/raw/blob.bin").method)
            val htmlEntry = zf.getEntry("assets/webui/sub/index.html")
            assertEquals(ZipEntry.DEFLATED, htmlEntry.method)
            assertTrue(htmlEntry.compressedSize < htmlEntry.size)
            assertEquals(ZipEntry.DEFLATED, zf.getEntry("assets/webui/sub/empty.txt").method)
        }
    }

    private fun writeJar(name: String, files: Map<String, ByteArray>): Path {
        val out = tempFolder.newFile(name).toPath()
        ZipOutputStream(out.toFile().outputStream()).use { zos ->
            for ((entryName, bytes) in files) {
                zos.putNextEntry(ZipEntry(entryName))
                zos.write(bytes)
                zos.closeEntry()
            }
        }
        return out
    }
}

package com.github.asl.sys.graphics

import com.github.asl.foundation.io.Elf64Inspector
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.util.zip.CRC32
import java.util.zip.Deflater
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class VulkanDriverStoreTest {
    @get:Rule
    val tempFolder = TemporaryFolder()

    @Test
    fun recommendsExpectedBuiltinsFromSocHints() {
        assertEquals(
            "builtin:turnip-a8xx",
            VulkanDriverCatalog.recommendedBuiltinId("SM8750", "qcom", "sun"),
        )
        assertEquals(
            "builtin:turnip-a8xx",
            VulkanDriverCatalog.recommendedBuiltinId("SM8850P", "qcom", "canoe"),
        )
        assertEquals(
            "builtin:turnip-a7xx",
            VulkanDriverCatalog.recommendedBuiltinId("SM8650", "qcom", "pineapple"),
        )
        assertEquals(
            "builtin:turnip-a7xx",
            VulkanDriverCatalog.recommendedBuiltinId("unknown", "qcom", "lahaina"),
        )
        assertEquals(
            "builtin:panvk",
            VulkanDriverCatalog.recommendedBuiltinId("MT6991", "mt6991", ""),
        )
        assertEquals(
            "builtin:panvk",
            VulkanDriverCatalog.recommendedBuiltinId("Exynos 2400", "s5e9945", ""),
        )
        assertEquals(
            "builtin:panvk",
            VulkanDriverCatalog.recommendedBuiltinId("Tensor G4", "tokay", ""),
        )
        assertEquals(
            "builtin:panvk",
            VulkanDriverCatalog.recommendedBuiltinId("Kirin 9010", "", ""),
        )
        assertEquals(
            "builtin:panvk-bifrost",
            VulkanDriverCatalog.recommendedBuiltinId("Kirin 980", "", ""),
        )
        assertEquals(
            "builtin:panvk-bifrost",
            VulkanDriverCatalog.recommendedBuiltinId("unknown", "kirin980", ""),
        )
        assertEquals(
            "builtin:panvk-bifrost",
            VulkanDriverCatalog.recommendedBuiltinId("Kirin 990", "", ""),
        )
        assertEquals(
            "builtin:panvk-bifrost",
            VulkanDriverCatalog.recommendedBuiltinId("Exynos 9611", "", ""),
        )
        assertNull(VulkanDriverCatalog.recommendedBuiltinId("unknown", "ranchu", "goldfish"))
    }

    @Test
    fun listStateIncludesCatalogAndPrunesMissingCustomDrivers() {
        val root = tempFolder.newFolder("store-list")
        val store = createStore(
            root = root,
            apiLevel = 35,
            extractedBundles = setOf(TurnipZstdBundle.Spec.id),
            recommendedId = "builtin:turnip-a7xx",
        )
        val rawSo = writeFakeElf("vulkan.custom.so")
        val imported = store.importFromFile(rawSo, "vulkan.custom.so")

        val before = store.listState()
        assertEquals("system", before.defaultDriverId)
        assertEquals(35, before.deviceApiLevel)
        assertEquals(6, before.drivers.size)
        assertEquals("system", before.drivers[0].id)
        assertTrue(before.drivers.first { it.id == "builtin:turnip-a7xx" }.extracted)
        assertTrue(before.drivers.first { it.id == "builtin:turnip-a7xx" }.recommended)
        assertEquals(30, before.drivers.first { it.id == "builtin:turnip-a7xx" }.minApi)
        assertFalse(before.drivers.first { it.id == "builtin:panvk" }.extracted)
        assertEquals(29, before.drivers.first { it.id == "builtin:panvk" }.minApi)
        assertFalse(before.drivers.first { it.id == "builtin:panvk-bifrost" }.extracted)
        assertEquals(29, before.drivers.first { it.id == "builtin:panvk-bifrost" }.minApi)
        assertEquals(imported.id, before.drivers.last().id)

        store.setDefaultDriver(imported.id)
        val hex16 = imported.id.removePrefix(VulkanDriverCatalog.CUSTOM_PREFIX)
        File(File(File(root, "custom"), hex16), imported.libraryName).delete()

        val after = store.listState()
        assertEquals("system", after.defaultDriverId)
        assertEquals(5, after.drivers.size)
    }

    @Test
    fun setDefaultDriverEnforcesMinimumApiAndExistence() {
        val root = tempFolder.newFolder("store-api")
        val api29Store = createStore(root = root, apiLevel = 29)
        assertEquals("builtin:panvk", api29Store.setDefaultDriver("builtin:panvk").defaultDriverId)
        assertEquals(
            "builtin:panvk-bifrost",
            api29Store.setDefaultDriver("builtin:panvk-bifrost").defaultDriverId,
        )
        assertThrows<IllegalArgumentException> {
            api29Store.setDefaultDriver("builtin:turnip-a7xx")
        }
        assertThrows<IllegalArgumentException> {
            api29Store.setDefaultDriver("builtin:turnip-a8xx")
        }
        assertThrows<IllegalArgumentException> { api29Store.setDefaultDriver("builtin:unknown") }
        assertThrows<IllegalArgumentException> {
            api29Store.setDefaultDriver("custom:0123456789abcdef")
        }
        assertThrows<IllegalArgumentException> { api29Store.setDefaultDriver("invalid") }

        val api30Store = createStore(root = root, apiLevel = 30)
        assertEquals(
            "builtin:turnip-a7xx",
            api30Store.setDefaultDriver("builtin:turnip-a7xx").defaultDriverId,
        )
    }

    @Test
    fun importsRawElfWithEitherHmiOrVkIcdExport() {
        val root = tempFolder.newFolder("store-elf")
        val hmiStore = createStore(
            root = root,
            elfInspector = { file, _ ->
                elfInfo(file.length(), missingExports = listOf("vk_icdGetInstanceProcAddr"))
            },
        )
        val hmiRecord = hmiStore.importFromFile(writeFakeElf("turnip.so"), "turnip.so")
        assertTrue(hmiRecord.id.startsWith("custom:"))
        assertEquals(29, hmiRecord.minApi)

        val icdStore = createStore(
            root = root,
            elfInspector = { file, _ ->
                elfInfo(file.length(), missingExports = listOf("HMI"))
            },
        )
        val icdRecord = icdStore.importFromFile(writeFakeElf("panvk.so"), "panvk.so")
        assertTrue(icdRecord.id.startsWith("custom:"))

        val missingBothStore = createStore(
            root = root,
            elfInspector = { file, _ ->
                elfInfo(file.length(), missingExports = VulkanDriverCatalog.ICD_EXPORT_CANDIDATES)
            },
        )
        assertThrows<IllegalArgumentException> {
            missingBothStore.importFromFile(writeFakeElf("not-icd.so"), "not-icd.so")
        }
        assertStagingEmpty(root)
    }

    @Test
    fun enforces16KbAlignmentAndRejectsBadMagic() {
        val root = tempFolder.newFolder("store-align")
        val nonAlignedInspector: (File, List<String>) -> Elf64Inspector.SharedLibraryInfo =
            { file, _ -> elfInfo(file.length(), is16KbAligned = false, minLoadAlign = 4096L) }
        val old4k = writeFakeElf("old4k.so")
        val page16kStore = createStore(
            root = root,
            systemPageSize = 16_384L,
            elfInspector = nonAlignedInspector,
        )
        assertThrows<IllegalArgumentException> {
            page16kStore.importFromFile(old4k, "old4k.so")
        }

        val page4kStore = createStore(
            root = root,
            systemPageSize = 4_096L,
            elfInspector = nonAlignedInspector,
        )
        val imported = page4kStore.importFromFile(old4k, "old4k.so")
        assertFalse(imported.pageAligned16K)

        val badMagic = tempFolder.newFile("garbage.bin").apply { writeText("not-a-driver") }
        assertThrows<IllegalArgumentException> {
            page4kStore.importFromFile(badMagic, "garbage.bin")
        }
        assertStagingEmpty(root)
    }

    @Test
    fun importsZipWithMetaJsonAndHandlesReimportIdempotently() {
        val root = tempFolder.newFolder("store-zip")
        val store = createStore(root = root, apiLevel = 35)
        val payload = elfBytes("same-driver")
        val zipV1 = writeZip(
            "turnip-v1.adpkg.zip",
            mapOf(
                "meta.json" to (
                    """{"name":"Turnip Custom","description":"Test","driverVersion":"1.0",""" +
                        """"author":"Dev","libraryName":"libdrv.so","minApi":27,"extra":true}"""
                    ).encodeToByteArray(),
                "libdrv.so" to payload,
            ),
        )
        val first = store.importFromFile(zipV1, "turnip-v1.adpkg.zip")
        assertEquals("Turnip Custom", first.name)
        assertEquals("1.0", first.version)
        assertEquals("Dev", first.vendor)
        assertEquals("libdrv.so", first.libraryName)
        assertEquals(29, first.minApi)

        val zipV2 = writeZip(
            "turnip-v2.adpkg.zip",
            mapOf(
                "meta.json" to (
                    """{"name":"Turnip Custom R2","vendor":"Mesa","libraryName":"libdrv.so",""" +
                        """"minApi":31}"""
                    ).encodeToByteArray(),
                "libdrv.so" to payload,
            ),
        )
        val second = store.importFromFile(zipV2, "turnip-v2.adpkg.zip")
        assertEquals(first.id, second.id)
        assertEquals("Turnip Custom R2", second.name)
        assertEquals("Mesa", second.vendor)
        assertEquals(31, second.minApi)
        assertEquals(6, store.listState().drivers.size)
    }

    @Test
    fun rejectsUnsafeOrAmbiguousZipArchivesAndCleansStaging() {
        val root = tempFolder.newFolder("store-unsafe-zip")
        val store = createStore(root = root)
        val twoSoZip = writeZip(
            "two.zip",
            mapOf("a.so" to elfBytes("a"), "b.so" to elfBytes("b")),
        )
        assertThrows<IllegalArgumentException> { store.importFromFile(twoSoZip, "two.zip") }

        val nestedZip = writeZip("nested.zip", mapOf("sub/driver.so" to elfBytes("sub")))
        assertThrows<IllegalArgumentException> { store.importFromFile(nestedZip, "nested.zip") }

        val traversalZip = writeZip("trav.zip", mapOf("../evil.so" to elfBytes("evil")))
        assertThrows<IllegalArgumentException> { store.importFromFile(traversalZip, "trav.zip") }

        val tooManyEntries = (1..17).associate { "f$it.txt" to byteArrayOf(1) }
        val bigCountZip = writeZip("many.zip", tooManyEntries)
        assertThrows<IllegalArgumentException> { store.importFromFile(bigCountZip, "many.zip") }

        val symlinkZip = writeZipWithUnixSymlink("symlink.zip", "link.so", "/etc/passwd")
        assertThrows<IllegalArgumentException> { store.importFromFile(symlinkZip, "symlink.zip") }

        assertStagingEmpty(root)
    }

    @Test
    fun deleteAndResolveForLaunchEnforceStrictContracts() {
        val root = tempFolder.newFolder("store-resolve")
        val bundleDir = tempFolder.newFolder("bundle-dir")
        val panvkFile = File(bundleDir, "libvulkan_panfrost.so").apply { writeBytes(elfBytes("p")) }
        val panvkBifrostFile = File(bundleDir, "libvulkan_panfrost_bifrost.so")
            .apply { writeBytes(elfBytes("b")) }
        var extractCalls = 0
        val store = createStore(
            root = root,
            apiLevel = 29,
            bundleDirResolver = { bundle ->
                extractCalls++
                if (bundle.id == PanvkZstdBundle.Spec.id) bundleDir else null
            },
        )
        assertNull(store.resolveForLaunch(null))
        assertNull(store.resolveForLaunch("system"))
        assertEquals(0, extractCalls)

        assertEquals(panvkFile.absolutePath, store.resolveForLaunch("builtin:panvk"))
        assertEquals(1, extractCalls)
        assertEquals(
            panvkBifrostFile.absolutePath,
            store.resolveForLaunch("builtin:panvk-bifrost"),
        )
        assertEquals(2, extractCalls)
        assertThrows<IllegalStateException> { store.resolveForLaunch("builtin:turnip-a7xx") }
        assertThrows<IllegalArgumentException> { store.resolveForLaunch("builtin:missing") }

        val imported = store.importFromFile(writeFakeElf("custom.so"), "custom.so")
        val customPath = store.resolveForLaunch(imported.id)
        assertNotNull(customPath)
        assertTrue(File(checkNotNull(customPath)).isFile)

        store.setDefaultDriver(imported.id)
        assertEquals(customPath, store.resolveForLaunch(null))

        val explicit = writeFakeElf("explicit.so")
        assertEquals(explicit.absolutePath, store.resolveForLaunch(explicit.absolutePath))
        assertThrows<IllegalStateException> {
            store.resolveForLaunch(File(root, "does-not-exist.so").absolutePath)
        }
        assertThrows<IllegalArgumentException> { store.deleteCustomDriver("builtin:panvk") }
        assertThrows<IllegalArgumentException> {
            store.deleteCustomDriver("builtin:panvk-bifrost")
        }

        val afterDelete = store.deleteCustomDriver(imported.id)
        assertEquals("system", afterDelete.defaultDriverId)
        assertFalse(File(customPath).exists())
        assertThrows<IllegalStateException> { store.resolveForLaunch(imported.id) }
    }

    private fun createStore(
        root: File,
        apiLevel: Int = 34,
        systemPageSize: Long = 16_384L,
        extractedBundles: Set<String> = emptySet(),
        recommendedId: String? = null,
        elfInspector: (File, List<String>) -> Elf64Inspector.SharedLibraryInfo = { file, _ ->
            elfInfo(file.length())
        },
        bundleDirResolver: (com.github.asl.foundation.io.ZstdBundle) -> File? = { null },
    ): VulkanDriverStore = VulkanDriverStore(
        rootDir = root,
        deviceApiLevel = apiLevel,
        systemPageSize = systemPageSize,
        deviceSocProvider = { "SM8650" },
        recommendationProvider = { recommendedId },
        elfInspector = elfInspector,
        bundleDirResolver = bundleDirResolver,
        bundleExtractedChecker = { it.id in extractedBundles },
        atomicWriter = { file, bytes ->
            file.parentFile?.mkdirs()
            val tmp = File(file.parentFile, ".${file.name}.tmp")
            tmp.writeBytes(bytes)
            Files.move(
                tmp.toPath(),
                file.toPath(),
                StandardCopyOption.ATOMIC_MOVE,
                StandardCopyOption.REPLACE_EXISTING,
            )
        },
        nowEpochMs = { 1_700_000_000_000L },
    )

    private fun elfInfo(
        size: Long,
        minLoadAlign: Long = 16_384L,
        is16KbAligned: Boolean = true,
        missingExports: List<String> = listOf("HMI"),
    ) = Elf64Inspector.SharedLibraryInfo(
        fileSize = size,
        minLoadAlign = minLoadAlign,
        is16KbAligned = is16KbAligned,
        soname = "libvulkan_test.so",
        neededLibraries = listOf("libc.so"),
        missingExports = missingExports,
    )

    private fun writeFakeElf(name: String): File =
        tempFolder.newFile(name).apply { writeBytes(elfBytes(name)) }

    private fun elfBytes(tag: String): ByteArray =
        byteArrayOf(0x7F, 0x45, 0x4C, 0x46, 0x02, 0x01, 0x01, 0x00) + tag.encodeToByteArray()

    private fun writeZip(name: String, entries: Map<String, ByteArray>): File {
        val file = tempFolder.newFile(name)
        ZipOutputStream(FileOutputStream(file)).use { out ->
            for ((entryName, content) in entries) {
                out.putNextEntry(ZipEntry(entryName))
                out.write(content)
                out.closeEntry()
            }
        }
        return file
    }

    private fun writeZipWithUnixSymlink(name: String, entryName: String, target: String): File {
        val file = tempFolder.newFile(name)
        val nameBytes = entryName.encodeToByteArray()
        val data = target.encodeToByteArray()
        val crc = CRC32().apply { update(data) }.value.toInt()
        val out = ByteArrayOutputStream()

        fun put16(v: Int) = out.write(
            ByteBuffer.allocate(2).order(ByteOrder.LITTLE_ENDIAN).putShort(v.toShort()).array(),
        )

        fun put32(v: Int) = out.write(
            ByteBuffer.allocate(4).order(ByteOrder.LITTLE_ENDIAN).putInt(v).array(),
        )

        // Local file header (stored).
        put32(0x04034b50)
        put16(20)
        put16(0)
        put16(Deflater.NO_COMPRESSION)
        put16(0)
        put16(0)
        put32(crc)
        put32(data.size)
        put32(data.size)
        put16(nameBytes.size)
        put16(0)
        out.write(nameBytes)
        out.write(data)

        val cdOffset = out.size()
        // Central directory header with Unix host OS (3) and S_IFLNK (0xA000).
        put32(0x02014b50)
        put16((3 shl 8) or 20)
        put16(20)
        put16(0)
        put16(Deflater.NO_COMPRESSION)
        put16(0)
        put16(0)
        put32(crc)
        put32(data.size)
        put32(data.size)
        put16(nameBytes.size)
        put16(0)
        put16(0)
        put16(0)
        put16(0)
        put32(0xA1FF shl 16)
        put32(0)
        out.write(nameBytes)

        val cdSize = out.size() - cdOffset
        // End of central directory.
        put32(0x06054b50)
        put16(0)
        put16(0)
        put16(1)
        put16(1)
        put32(cdSize)
        put32(cdOffset)
        put16(0)

        file.writeBytes(out.toByteArray())
        return file
    }

    private fun assertStagingEmpty(root: File) {
        val staging = File(root, ".staging")
        val leftovers = staging.listFiles().orEmpty()
        assertTrue("Expected empty staging dir, found ${leftovers.toList()}", leftovers.isEmpty())
    }

    private inline fun <reified T : Throwable> assertThrows(block: () -> Unit) {
        val caught = try {
            block()
            null
        } catch (error: Throwable) {
            error
        }
        assertTrue(
            "Expected ${T::class.java.simpleName}, got ${caught?.javaClass?.simpleName}: " +
                "${caught?.message}",
            caught is T,
        )
    }
}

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
    fun recommendsBuiltinFromGpuRendererWithoutMisclassifyingNonMaliSocs() {
        val expected = listOf(
            Triple("Qualcomm", "Adreno (TM) 750", "builtin:turnip"),
            Triple(
                "Google Inc. (Qualcomm)",
                "ANGLE (Qualcomm, Adreno (TM) 830, OpenGL ES 3.2)",
                "builtin:turnip",
            ),
            Triple("Samsung Electronics Co., Ltd.", "Samsung Xclipse 940", "builtin:radv-xclipse"),
            Triple("ARM", "Mali-G76 MP10", "builtin:panvk-bifrost"),
            Triple("ARM", "Mali-G52 MC2", "builtin:panvk-bifrost"),
            Triple("ARM", "Mali-G715-Immortalis MC11", "builtin:panvk"),
            Triple("ARM", "Immortalis-G925 MC12", "builtin:panvk"),
            Triple("ARM", "Mali-G1-Ultra", "builtin:panvk"),
            // Non-Mali / legacy / software GPUs must return null (Tensor G5 PowerVR, Kirin 9010
            // Maleoon, MT6855 PowerVR, legacy Adreno 5xx, Midgard Mali-T880, SwiftShader).
            Triple("Imagination Technologies", "PowerVR D-Series DXT-48-1536", null),
            Triple("Imagination Technologies", "PowerVR B-Series BXM-8-256", null),
            Triple("Huawei", "Maleoon 910", null),
            Triple("Qualcomm", "Adreno (TM) 540", null),
            Triple("ARM", "Mali-T880", null),
            Triple("Google Inc.", "Android Emulator OpenGL ES Translator (SwiftShader)", null),
            Triple("", "", null),
        )
        for ((vendor, renderer, driverId) in expected) {
            assertEquals(
                "Unexpected recommendation for ($vendor, $renderer)",
                driverId,
                VulkanDriverCatalog.recommendedBuiltinId(vendor, renderer),
            )
        }
    }

    @Test
    fun builtinsCarryBuildGeneratedSizesAndVersions() {
        assertEquals(4, VulkanDriverCatalog.BUILTINS.size)
        for (spec in VulkanDriverCatalog.BUILTINS) {
            assertTrue("Expected positive sizeBytes for ${spec.id}", spec.sizeBytes > 0L)
            assertTrue("Expected non-empty version for ${spec.id}", spec.version.isNotBlank())
        }
    }

    @Test
    fun cachesGpuProbePerBuildFingerprintAndAcceptsIsolatedGraphicsProbe() {
        val root = tempFolder.newFolder("store-gpu-cache")
        var probeCalls = 0
        val fp1Store = createStore(
            root = root,
            buildFingerprint = "vendor/device:15/AP4A",
            gpuProbeProvider = {
                probeCalls++
                HostGpuProbe.GpuIdentity("Qualcomm", "Adreno (TM) 750")
            },
        )
        val first = fp1Store.listState()
        assertEquals(1, probeCalls)
        assertTrue(first.drivers.first { it.id == "builtin:turnip" }.recommended)

        // Second query under the same Build.FINGERPRINT reuses disk cache without re-probing.
        val second = fp1Store.listState()
        assertEquals(1, probeCalls)
        assertTrue(second.drivers.first { it.id == "builtin:turnip" }.recommended)

        // OS update changes Build.FINGERPRINT -> invalidates cache and re-probes once.
        val fp2Store = createStore(
            root = root,
            buildFingerprint = "vendor/device:16/BP1A",
            gpuProbeProvider = {
                probeCalls++
                HostGpuProbe.GpuIdentity("Imagination Technologies", "PowerVR D-Series DXT")
            },
        )
        val afterOta = fp2Store.listState()
        assertEquals(2, probeCalls)
        assertTrue(afterOta.drivers.none { it.recommended })

        // Authoritative probe recorded by isolated :graphics process refreshes cache directly.
        fp2Store.recordGpuProbe("Samsung Electronics Co., Ltd.", "Samsung Xclipse 940")
        val afterRecord = fp2Store.listState()
        assertEquals(2, probeCalls)
        assertTrue(afterRecord.drivers.first { it.id == "builtin:radv-xclipse" }.recommended)
    }

    @Test
    fun listStateIncludesCatalogAndPrunesMissingCustomDrivers() {
        val root = tempFolder.newFolder("store-list")
        val store = createStore(
            root = root,
            apiLevel = 35,
            installedSplits = setOf("graphics_turnip"),
            gpuIdentity = HostGpuProbe.GpuIdentity("Qualcomm", "Adreno (TM) 750"),
        )
        val rawSo = writeFakeElf("vulkan.custom.so")
        val imported = store.importFromFile(rawSo, "vulkan.custom.so")

        val before = store.listState()
        assertEquals("system", before.defaultDriverId)
        assertEquals(35, before.deviceApiLevel)
        assertEquals(6, before.drivers.size)
        assertEquals("system", before.drivers[0].id)
        assertTrue(before.drivers[0].installed)
        assertEquals("", before.drivers[0].splitName)

        val turnip = before.drivers.first { it.id == "builtin:turnip" }
        assertTrue(turnip.installed)
        assertEquals("graphics_turnip", turnip.splitName)
        assertTrue(turnip.recommended)
        assertEquals(30, turnip.minApi)
        assertEquals("libvulkan_freedreno.so", turnip.libraryName)

        val panvk = before.drivers.first { it.id == "builtin:panvk" }
        assertFalse(panvk.installed)
        assertEquals("graphics_panvk", panvk.splitName)
        assertEquals(29, panvk.minApi)

        val radv = before.drivers.first { it.id == "builtin:radv-xclipse" }
        assertFalse(radv.installed)
        assertEquals("graphics_radv", radv.splitName)
        assertEquals(30, radv.minApi)
        assertEquals("libvulkan_radeon.so", radv.libraryName)

        assertEquals(imported.id, before.drivers.last().id)
        assertTrue(before.drivers.last().installed)

        store.setDefaultDriver(imported.id)
        val hex16 = imported.id.removePrefix(VulkanDriverCatalog.CUSTOM_PREFIX)
        File(File(File(root, "custom"), hex16), imported.libraryName).delete()

        val after = store.listState()
        assertEquals("system", after.defaultDriverId)
        assertEquals(5, after.drivers.size)
    }

    @Test
    fun setDefaultDriverEnforcesInstalledSplitMinimumApiAndExistence() {
        val root = tempFolder.newFolder("store-api")
        val allSplits = setOf("graphics_turnip", "graphics_panvk", "graphics_radv")
        val api29Store = createStore(root = root, apiLevel = 29, installedSplits = allSplits)
        assertEquals("builtin:panvk", api29Store.setDefaultDriver("builtin:panvk").defaultDriverId)
        assertEquals(
            "builtin:panvk-bifrost",
            api29Store.setDefaultDriver("builtin:panvk-bifrost").defaultDriverId,
        )
        assertThrows<IllegalArgumentException> { api29Store.setDefaultDriver("builtin:turnip") }
        assertThrows<IllegalArgumentException> {
            api29Store.setDefaultDriver("builtin:radv-xclipse")
        }
        assertThrows<IllegalArgumentException> { api29Store.setDefaultDriver("builtin:unknown") }
        assertThrows<IllegalArgumentException> {
            api29Store.setDefaultDriver("custom:0123456789abcdef")
        }
        assertThrows<IllegalArgumentException> { api29Store.setDefaultDriver("invalid") }

        val uninstalledStore = createStore(
            root = root,
            apiLevel = 35,
            installedSplits = setOf("graphics_panvk"),
        )
        assertThrows<IllegalArgumentException> {
            uninstalledStore.setDefaultDriver("builtin:turnip")
        }
        assertThrows<IllegalArgumentException> {
            uninstalledStore.setDefaultDriver("builtin:radv-xclipse")
        }

        val api30Store = createStore(root = root, apiLevel = 30, installedSplits = allSplits)
        assertEquals(
            "builtin:turnip",
            api30Store.setDefaultDriver("builtin:turnip").defaultDriverId,
        )
        assertEquals(
            "builtin:radv-xclipse",
            api30Store.setDefaultDriver("builtin:radv-xclipse").defaultDriverId,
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
        val panvkApk = "/data/app/pkg/split_graphics_panvk.apk"
        var resolveCalls = 0
        val store = createStore(
            root = root,
            apiLevel = 29,
            installedSplits = setOf("graphics_panvk", "graphics_turnip"),
            builtinDriverPathResolver = { spec ->
                resolveCalls++
                if (spec.splitName == "graphics_panvk") {
                    "$panvkApk!/lib/arm64-v8a/${spec.libraryName}"
                } else {
                    null
                }
            },
        )
        assertNull(store.resolveForLaunch(null))
        assertNull(store.resolveForLaunch("system"))
        assertEquals(0, resolveCalls)

        assertEquals(
            "$panvkApk!/lib/arm64-v8a/libvulkan_panfrost.so",
            store.resolveForLaunch("builtin:panvk"),
        )
        assertEquals(
            "$panvkApk!/lib/arm64-v8a/libvulkan_panfrost_bifrost.so",
            store.resolveForLaunch("builtin:panvk-bifrost"),
        )
        assertEquals(2, resolveCalls)
        // turnip is installed but API 29 < minApi 30; radv split is not installed.
        assertThrows<IllegalStateException> { store.resolveForLaunch("builtin:turnip") }
        assertThrows<IllegalStateException> { store.resolveForLaunch("builtin:radv-xclipse") }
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
        assertThrows<IllegalArgumentException> { store.deleteCustomDriver("builtin:turnip") }

        val afterDelete = store.deleteCustomDriver(imported.id)
        assertEquals("system", afterDelete.defaultDriverId)
        assertFalse(File(customPath).exists())
        assertThrows<IllegalStateException> { store.resolveForLaunch(imported.id) }
    }

    @Test
    fun resolveForLaunchResolvesAllBuiltinsOnApi30PlusAndDetectsUninstalledDefault() {
        val root = tempFolder.newFolder("store-resolve-api30")
        var installed = setOf("graphics_turnip", "graphics_panvk", "graphics_radv")
        val store = createStore(
            root = root,
            apiLevel = 30,
            installedSplitsProvider = { installed },
            builtinDriverPathResolver = { spec ->
                "/data/app/pkg/split_${spec.splitName}.apk!/lib/arm64-v8a/${spec.libraryName}"
            },
        )

        assertEquals(
            "/data/app/pkg/split_graphics_turnip.apk!/lib/arm64-v8a/libvulkan_freedreno.so",
            store.resolveForLaunch("builtin:turnip"),
        )
        assertEquals(
            "/data/app/pkg/split_graphics_panvk.apk!/lib/arm64-v8a/libvulkan_panfrost.so",
            store.resolveForLaunch("builtin:panvk"),
        )
        assertEquals(
            "/data/app/pkg/split_graphics_panvk.apk!/lib/arm64-v8a/libvulkan_panfrost_bifrost.so",
            store.resolveForLaunch("builtin:panvk-bifrost"),
        )
        assertEquals(
            "/data/app/pkg/split_graphics_radv.apk!/lib/arm64-v8a/libvulkan_radeon.so",
            store.resolveForLaunch("builtin:radv-xclipse"),
        )

        // Persist builtin:turnip as default, then simulate uninstalling graphics_turnip split.
        store.setDefaultDriver("builtin:turnip")
        installed = setOf("graphics_panvk")
        val state = store.listState()
        assertEquals("builtin:turnip", state.defaultDriverId)
        assertFalse(state.drivers.first { it.id == "builtin:turnip" }.installed)
        assertThrows<IllegalStateException> { store.resolveForLaunch(null) }
    }

    @Test
    fun resolveSplitLibraryPathHandlesNativeDirDirectSplitAndAabAbiSplits() {
        val nativeDir = tempFolder.newFolder("native-lib-dir")
        val extractedTurnip = File(nativeDir, "libvulkan_freedreno.so").apply {
            writeBytes(elfBytes("extracted"))
        }
        assertEquals(
            extractedTurnip.absolutePath,
            VulkanDriverStore.resolveSplitLibraryPath(
                splitName = "graphics_turnip",
                libraryName = "libvulkan_freedreno.so",
                nativeLibraryDir = nativeDir.absolutePath,
                splitNames = null,
                splitSourceDirs = null,
            ),
        )

        val turnipApk = writeZip(
            "split_graphics_turnip.apk",
            mapOf("lib/arm64-v8a/libvulkan_freedreno.so" to elfBytes("turnip")),
        )
        val panvkMasterApk = writeZip(
            "split_graphics_panvk.apk",
            mapOf("AndroidManifest.xml" to byteArrayOf(1, 2, 3)),
        )
        val panvkAbiApk = writeZip(
            "split_graphics_panvk.config.arm64_v8a.apk",
            mapOf(
                "lib/arm64-v8a/libvulkan_panfrost.so" to elfBytes("panvk"),
                "lib/arm64-v8a/libvulkan_panfrost_bifrost.so" to elfBytes("bifrost"),
            ),
        )
        val radvApk = writeZip(
            "split_graphics_radv.apk",
            mapOf("lib/arm64-v8a/libvulkan_radeon.so" to elfBytes("radv")),
        )
        val emptyLibApk = writeZip(
            "split_empty.apk",
            mapOf("lib/arm64-v8a/libvulkan_freedreno.so" to ByteArray(0)),
        )

        val splitNames = arrayOf(
            "graphics_turnip",
            "graphics_panvk",
            "graphics_panvk.config.arm64_v8a",
            "graphics_radv",
        )
        val splitDirs = arrayOf(
            turnipApk.absolutePath,
            panvkMasterApk.absolutePath,
            panvkAbiApk.absolutePath,
            radvApk.absolutePath,
        )

        assertEquals(
            "${turnipApk.absolutePath}!/lib/arm64-v8a/libvulkan_freedreno.so",
            VulkanDriverStore.resolveSplitLibraryPath(
                splitName = "graphics_turnip",
                libraryName = "libvulkan_freedreno.so",
                nativeLibraryDir = null,
                splitNames = splitNames,
                splitSourceDirs = splitDirs,
            ),
        )
        assertEquals(
            "${panvkAbiApk.absolutePath}!/lib/arm64-v8a/libvulkan_panfrost.so",
            VulkanDriverStore.resolveSplitLibraryPath(
                splitName = "graphics_panvk",
                libraryName = "libvulkan_panfrost.so",
                nativeLibraryDir = null,
                splitNames = splitNames,
                splitSourceDirs = splitDirs,
            ),
        )
        assertEquals(
            "${panvkAbiApk.absolutePath}!/lib/arm64-v8a/libvulkan_panfrost_bifrost.so",
            VulkanDriverStore.resolveSplitLibraryPath(
                splitName = "graphics_panvk",
                libraryName = "libvulkan_panfrost_bifrost.so",
                nativeLibraryDir = null,
                splitNames = splitNames,
                splitSourceDirs = splitDirs,
            ),
        )
        assertEquals(
            "${radvApk.absolutePath}!/lib/arm64-v8a/libvulkan_radeon.so",
            VulkanDriverStore.resolveSplitLibraryPath(
                splitName = "graphics_radv",
                libraryName = "libvulkan_radeon.so",
                nativeLibraryDir = null,
                splitNames = splitNames,
                splitSourceDirs = splitDirs,
            ),
        )
        assertNull(
            VulkanDriverStore.resolveSplitLibraryPath(
                splitName = "graphics_turnip",
                libraryName = "libvulkan_radeon.so",
                nativeLibraryDir = null,
                splitNames = splitNames,
                splitSourceDirs = splitDirs,
            ),
        )
        assertNull(
            VulkanDriverStore.resolveSplitLibraryPath(
                splitName = "graphics_turnip",
                libraryName = "libvulkan_freedreno.so",
                nativeLibraryDir = null,
                splitNames = arrayOf("graphics_turnip"),
                splitSourceDirs = arrayOf(emptyLibApk.absolutePath),
            ),
        )

        assertEquals(
            setOf("graphics_turnip", "graphics_panvk", "graphics_radv"),
            VulkanDriverSplitProbe.installedSplitNames(
                nativeLibraryDir = null,
                splitNames = splitNames,
                splitSourceDirs = splitDirs,
            ),
        )
        // Half-installed AAB split (master APK present, ABI config APK missing) reports uninstalled.
        assertEquals(
            emptySet<String>(),
            VulkanDriverSplitProbe.installedSplitNames(
                nativeLibraryDir = null,
                splitNames = arrayOf("graphics_panvk"),
                splitSourceDirs = arrayOf(panvkMasterApk.absolutePath),
            ),
        )
        // Extracted nativeLibraryDir fallback reports turnip installed without split APKs.
        assertEquals(
            setOf("graphics_turnip"),
            VulkanDriverSplitProbe.installedSplitNames(
                nativeLibraryDir = nativeDir.absolutePath,
                splitNames = null,
                splitSourceDirs = null,
            ),
        )
    }

    private fun createStore(
        root: File,
        apiLevel: Int = 34,
        systemPageSize: Long = 16_384L,
        installedSplits: Set<String> = emptySet(),
        installedSplitsProvider: () -> Set<String> = { installedSplits },
        buildFingerprint: String = "test/fingerprint:14/UQ1A",
        gpuIdentity: HostGpuProbe.GpuIdentity? = null,
        gpuProbeProvider: () -> HostGpuProbe.GpuIdentity? = { gpuIdentity },
        elfInspector: (File, List<String>) -> Elf64Inspector.SharedLibraryInfo = { file, _ ->
            elfInfo(file.length())
        },
        builtinDriverPathResolver: (VulkanDriverCatalog.BuiltinSpec) -> String? = { null },
    ): VulkanDriverStore = VulkanDriverStore(
        rootDir = root,
        deviceApiLevel = apiLevel,
        systemPageSize = systemPageSize,
        deviceSocProvider = { "SM8650" },
        buildFingerprint = buildFingerprint,
        gpuProbeProvider = gpuProbeProvider,
        elfInspector = elfInspector,
        installedSplitsProvider = installedSplitsProvider,
        builtinDriverPathResolver = builtinDriverPathResolver,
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

    private inline fun <reified T : Throwable> assertThrows(block: () -> Unit): T {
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
        return caught as T
    }
}

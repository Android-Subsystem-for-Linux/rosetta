package com.github.asl.rosetta.dashboard

import com.github.asl.dashboard.proto.AppInstallMode
import com.github.asl.dashboard.proto.SplitApkCategory
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class InstalledSplitsInspectorTest {
    @Test
    fun monolithicModeReportsBundledFeaturesWithoutVendorInferenceBackends() {
        val discovered = setOf(
            "graphics",
            "audio",
            "codec",
            "camera",
            "bluetooth",
            "inference",
            "tpm",
            "devtools",
        )
        val info = InstalledSplitsInspector.inspect(
            packageName = "com.github.asl.rosetta",
            versionName = "1.2.3",
            versionCode = 42L,
            baseApkSizeBytes = 100_000L,
            splits = emptyList(),
            discoveredFeatureIds = discovered,
        )

        assertEquals("com.github.asl.rosetta", info.packageName)
        assertEquals("1.2.3", info.versionName)
        assertEquals(42L, info.versionCode)
        assertEquals(AppInstallMode.APP_INSTALL_MODE_MONOLITHIC, info.installMode)
        assertEquals(100_000L, info.baseApkSizeBytes)
        assertEquals(100_000L, info.totalApkSizeBytes)
        assertTrue(info.splitApksList.isEmpty())
        assertEquals(
            InstalledSplitsInspector.FEATURE_MODULE_IDS,
            info.featureModulesList.map { it.id },
        )

        val byId = info.featureModulesList.associateBy { it.id }
        for (id in discovered) {
            val module = byId.getValue(id)
            assertTrue("$id should be installed", module.installed)
            assertTrue("$id should be bundled in base", module.bundledInBase)
            assertEquals(0L, module.splitSizeBytes)
        }
        for (
        absentId in listOf(
            "graphics_turnip",
            "graphics_panvk",
            "graphics_radv",
            "inference_qnn",
            "inference_neuropilot",
        )
        ) {
            val module = byId.getValue(absentId)
            assertFalse("$absentId should not be installed", module.installed)
            assertFalse("$absentId should not be bundled in base", module.bundledInBase)
            assertEquals(0L, module.splitSizeBytes)
        }
    }

    @Test
    fun splitModeCategorizesSplitsAndAggregatesFeatureConfigSizes() {
        val splits = listOf(
            InstalledSplitsInspector.SplitEntry("config.arm64_v8a", 50_000L),
            InstalledSplitsInspector.SplitEntry("config.xxhdpi", 10_000L),
            InstalledSplitsInspector.SplitEntry("config.en", 2_000L),
            InstalledSplitsInspector.SplitEntry("config.zh_CN", 2_500L),
            InstalledSplitsInspector.SplitEntry("config.es_419", 1_500L),
            InstalledSplitsInspector.SplitEntry("config.unknown", 500L),
            InstalledSplitsInspector.SplitEntry("graphics", 30_000L),
            InstalledSplitsInspector.SplitEntry("graphics.config.arm64_v8a", 70_000L),
            InstalledSplitsInspector.SplitEntry("graphics.config.xxxhdpi", 5_000L),
            InstalledSplitsInspector.SplitEntry("graphics_turnip", 10_000L),
            InstalledSplitsInspector.SplitEntry("graphics_turnip.config.arm64_v8a", 14_000_000L),
            InstalledSplitsInspector.SplitEntry("inference", 20_000L),
            InstalledSplitsInspector.SplitEntry("inference_qnn", 40_000L),
            InstalledSplitsInspector.SplitEntry("inference_qnn.config.arm64_v8a", 60_000L),
            InstalledSplitsInspector.SplitEntry("devtools", 15_000L),
            InstalledSplitsInspector.SplitEntry("unknown_split", 1_000L),
        )
        val info = InstalledSplitsInspector.inspect(
            packageName = "com.github.asl.rosetta",
            versionName = "2.0.0",
            versionCode = 100L,
            baseApkSizeBytes = 80_000L,
            splits = splits,
            discoveredFeatureIds = setOf(
                "graphics",
                "graphics_turnip",
                "inference",
                "inference_qnn",
                "devtools",
            ),
        )

        assertEquals(AppInstallMode.APP_INSTALL_MODE_SPLIT, info.installMode)
        assertEquals(80_000L, info.baseApkSizeBytes)
        assertEquals(80_000L + splits.sumOf { it.sizeBytes }, info.totalApkSizeBytes)

        val categories = info.splitApksList.associate { it.name to it.category }
        assertEquals(SplitApkCategory.SPLIT_APK_CATEGORY_ABI, categories["config.arm64_v8a"])
        assertEquals(SplitApkCategory.SPLIT_APK_CATEGORY_DENSITY, categories["config.xxhdpi"])
        assertEquals(SplitApkCategory.SPLIT_APK_CATEGORY_LANGUAGE, categories["config.en"])
        assertEquals(SplitApkCategory.SPLIT_APK_CATEGORY_LANGUAGE, categories["config.zh_CN"])
        assertEquals(SplitApkCategory.SPLIT_APK_CATEGORY_LANGUAGE, categories["config.es_419"])
        assertEquals(SplitApkCategory.SPLIT_APK_CATEGORY_OTHER, categories["config.unknown"])
        assertEquals(SplitApkCategory.SPLIT_APK_CATEGORY_FEATURE, categories["graphics"])
        assertEquals(
            SplitApkCategory.SPLIT_APK_CATEGORY_ABI,
            categories["graphics.config.arm64_v8a"],
        )
        assertEquals(
            SplitApkCategory.SPLIT_APK_CATEGORY_DENSITY,
            categories["graphics.config.xxxhdpi"],
        )
        assertEquals(SplitApkCategory.SPLIT_APK_CATEGORY_FEATURE, categories["graphics_turnip"])
        assertEquals(
            SplitApkCategory.SPLIT_APK_CATEGORY_ABI,
            categories["graphics_turnip.config.arm64_v8a"],
        )
        assertEquals(SplitApkCategory.SPLIT_APK_CATEGORY_FEATURE, categories["inference"])
        assertEquals(SplitApkCategory.SPLIT_APK_CATEGORY_FEATURE, categories["inference_qnn"])
        assertEquals(
            SplitApkCategory.SPLIT_APK_CATEGORY_ABI,
            categories["inference_qnn.config.arm64_v8a"],
        )
        assertEquals(SplitApkCategory.SPLIT_APK_CATEGORY_FEATURE, categories["devtools"])
        assertEquals(SplitApkCategory.SPLIT_APK_CATEGORY_OTHER, categories["unknown_split"])

        val byId = info.featureModulesList.associateBy { it.id }
        assertTrue(byId.getValue("graphics").installed)
        assertFalse(byId.getValue("graphics").bundledInBase)
        assertEquals(105_000L, byId.getValue("graphics").splitSizeBytes)

        assertTrue(byId.getValue("graphics_turnip").installed)
        assertFalse(byId.getValue("graphics_turnip").bundledInBase)
        assertEquals(14_010_000L, byId.getValue("graphics_turnip").splitSizeBytes)

        assertFalse(byId.getValue("graphics_panvk").installed)
        assertFalse(byId.getValue("graphics_radv").installed)

        assertTrue(byId.getValue("inference").installed)
        assertEquals(20_000L, byId.getValue("inference").splitSizeBytes)

        assertTrue(byId.getValue("inference_qnn").installed)
        assertEquals(100_000L, byId.getValue("inference_qnn").splitSizeBytes)

        assertTrue(byId.getValue("devtools").installed)
        assertEquals(15_000L, byId.getValue("devtools").splitSizeBytes)

        assertFalse(byId.getValue("audio").installed)
        assertFalse(byId.getValue("audio").bundledInBase)
        assertEquals(0L, byId.getValue("audio").splitSizeBytes)
    }

    @Test
    fun splitModeMarksHalfInstalledSplitWithoutSpiAsNotInstalled() {
        val info = InstalledSplitsInspector.inspect(
            packageName = "com.github.asl.rosetta",
            versionName = "2.0.0",
            versionCode = 100L,
            baseApkSizeBytes = 50_000L,
            splits = listOf(
                InstalledSplitsInspector.SplitEntry("camera", 12_000L),
                InstalledSplitsInspector.SplitEntry("camera.config.arm64_v8a", 8_000L),
                InstalledSplitsInspector.SplitEntry("audio", 9_000L),
            ),
            discoveredFeatureIds = setOf("audio", "tpm"),
        )

        val byId = info.featureModulesList.associateBy { it.id }
        val camera = byId.getValue("camera")
        assertFalse("camera split without SPI must report not installed", camera.installed)
        assertFalse(camera.bundledInBase)
        assertEquals(20_000L, camera.splitSizeBytes)

        val audio = byId.getValue("audio")
        assertTrue(audio.installed)
        assertEquals(9_000L, audio.splitSizeBytes)

        val tpm = byId.getValue("tpm")
        assertFalse("tpm SPI without split entry must report not installed", tpm.installed)
        assertEquals(0L, tpm.splitSizeBytes)
    }

    @Test
    fun categorizeSplitCoversAllAbisDensitiesAndRejectsUnknownFeaturePrefixes() {
        for (abi in listOf("arm64_v8a", "armeabi_v7a", "x86_64", "x86")) {
            assertEquals(
                SplitApkCategory.SPLIT_APK_CATEGORY_ABI,
                InstalledSplitsInspector.categorizeSplit("config.$abi"),
            )
        }
        for (density in listOf("ldpi", "mdpi", "tvdpi", "hdpi", "xhdpi", "xxhdpi", "xxxhdpi")) {
            assertEquals(
                SplitApkCategory.SPLIT_APK_CATEGORY_DENSITY,
                InstalledSplitsInspector.categorizeSplit("config.$density"),
            )
        }
        assertEquals(
            SplitApkCategory.SPLIT_APK_CATEGORY_LANGUAGE,
            InstalledSplitsInspector.categorizeSplit("audio.config.fil"),
        )
        assertEquals(
            SplitApkCategory.SPLIT_APK_CATEGORY_OTHER,
            InstalledSplitsInspector.categorizeSplit("bogus.config.arm64_v8a"),
        )
    }
}

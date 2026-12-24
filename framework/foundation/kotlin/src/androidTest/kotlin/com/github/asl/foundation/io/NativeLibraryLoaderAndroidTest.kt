package com.github.asl.foundation.io

import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.system.Os
import android.system.OsConstants
import androidx.test.ext.junit.runners.AndroidJUnit4
import com.facebook.soloader.SoLoader
import com.github.asl.foundation.os.AppGlobals
import java.io.File
import java.io.FileOutputStream
import java.nio.file.Files
import java.nio.file.attribute.PosixFilePermission
import java.util.zip.ZipFile
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class NativeLibraryLoaderAndroidTest {
    @Test
    fun decoupledBundleExtractionAndNativeLibraryLoaderWorkEndToEnd() = runBlocking {
        val app = AppGlobals.application
        val appInfo = app.packageManager.getApplicationInfo(
            app.packageName,
            PackageManager.GET_META_DATA,
        )
        assertTrue(
            "com.facebook.soloader.enabled must be overridden to true in merged manifest",
            appInfo.metaData?.getBoolean("com.facebook.soloader.enabled", false) == true,
        )

        val tempRoot = Files.createTempDirectory(
            app.noBackupFilesDir.toPath(),
            "zstd-bundle-android-test-",
        ).toFile()
        val bundle = object : ZstdBundle {
            override val id: String = "android-test-zstd"
            override val version: String = "1.0"
            override val assetPath: String = "synthetic"
            override val requiredFiles: Collection<String> = listOf(TEST_LIB_FILE)
        }
        try {
            ZstdBundles.extractAll(tempRoot, listOf(bundle)) { _, destDir ->
                val target = File(destDir, TEST_LIB_FILE)
                copyEntryFromInstalledApks(appInfo, "lib/arm64-v8a/$TEST_LIB_FILE", target)
                Os.chmod(target.absolutePath, OsConstants.S_IRUSR)
            }
            val bundleDir = requireNotNull(ZstdBundles.readyDir(tempRoot, bundle))
            val libFile = File(bundleDir, TEST_LIB_FILE)
            assertEquals(
                setOf(PosixFilePermission.OWNER_READ),
                Files.getPosixFilePermissions(libFile.toPath()),
            )

            NativeLibraryLoader.mountDirectories(listOf(bundleDir))
            NativeLibraryLoader.load(TEST_LIB_SHORT_NAME)
            val resolved = SoLoader.unpackLibraryAndDependencies(TEST_LIB_SHORT_NAME)
            assertEquals(libFile.canonicalFile, resolved.canonicalFile)
            assertFalse(
                "SOLOADER_DISABLE_BACKUP_SOSOURCE must prevent files/lib-main creation",
                File(app.filesDir, "lib-main").exists(),
            )
        } finally {
            tempRoot.deleteRecursively()
        }
    }

    private fun copyEntryFromInstalledApks(
        appInfo: ApplicationInfo,
        entryName: String,
        target: File,
    ) {
        val apkPaths = listOfNotNull(appInfo.sourceDir) + appInfo.splitSourceDirs.orEmpty()
        for (apkPath in apkPaths) {
            ZipFile(apkPath).use { apk ->
                val entry = apk.getEntry(entryName) ?: return@use
                apk.getInputStream(entry).use { input ->
                    FileOutputStream(target).use { output -> input.copyTo(output) }
                }
                return
            }
        }
        error("Missing $entryName across installed APKs: $apkPaths")
    }

    private companion object {
        const val TEST_LIB_SHORT_NAME = "zstd"
        const val TEST_LIB_FILE = "libzstd.so"
    }
}

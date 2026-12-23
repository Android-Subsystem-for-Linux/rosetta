package com.github.asl.foundation.io

import android.content.res.AssetManager
import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.nio.file.attribute.PosixFilePermission
import java.util.concurrent.Callable
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class CompressedNativeBundleTest {
    private class FakeLoader : CompressedNativeBundle.LoaderBackend {
        val mountedDirs = CopyOnWriteArrayList<String>()
        val loadedLibs = CopyOnWriteArrayList<String>()
        private val seen = HashSet<String>()

        override fun ensureMounted(directory: File) {
            val key = directory.canonicalPath
            synchronized(seen) {
                if (seen.add(key)) {
                    mountedDirs.add(key)
                }
            }
        }

        override fun loadLibrary(shortName: String) {
            loadedLibs.add(shortName)
        }
    }

    private val dummyAssets: AssetManager =
        AssetManager::class.java.getDeclaredConstructor().apply {
            isAccessible = true
        }.newInstance()

    private fun writeReadOnly(dir: File, name: String, content: String) {
        val target = File(dir, name)
        target.writeText(content)
        Files.setPosixFilePermissions(target.toPath(), setOf(PosixFilePermission.OWNER_READ))
    }

    private fun assertMode0400(file: File) {
        assertEquals(
            setOf(PosixFilePermission.OWNER_READ),
            Files.getPosixFilePermissions(file.toPath()),
        )
    }

    @Test
    fun extractsOnceSkipsOnReadyAndReusesAcrossStores() {
        val root = Files.createTempDirectory("compressed-bundle-test-").toFile()
        try {
            val extractCount = AtomicInteger(0)
            val loader = FakeLoader()
            val store = CompressedNativeBundle.Store(
                rootDirProvider = { root },
                loader = loader,
                extractToDir = { _, _, destDir, _ ->
                    extractCount.incrementAndGet()
                    writeReadOnly(destDir, "libalpha.so", "alpha")
                    writeReadOnly(destDir, "libbeta.so", "beta")
                    listOf("libalpha.so", "libbeta.so")
                },
            )

            // First mount extracts and mounts into loader.
            val first = store.mount(
                assets = dummyAssets,
                bundleId = "qnn",
                version = "2.53.0-ort2.9.0",
                assetPath = "inference/qnn/qnn.tar.zst",
                requiredFiles = listOf("libalpha.so", "libbeta.so"),
            )
            assertEquals(1, extractCount.get())
            assertEquals(listOf(first.directory.canonicalPath), loader.mountedDirs)
            assertEquals(File(first.directory, "libalpha.so"), first.file("libalpha.so"))
            first.loadLibraries(listOf("alpha", "beta"))
            assertEquals(listOf("alpha", "beta"), loader.loadedLibs)

            // Second mount hits .ready fast path and does not re-extract or re-register.
            store.mount(
                assets = dummyAssets,
                bundleId = "qnn",
                version = "2.53.0-ort2.9.0",
                assetPath = "inference/qnn/qnn.tar.zst",
                requiredFiles = listOf("libalpha.so", "libbeta.so"),
            )
            assertEquals(1, extractCount.get())
            assertEquals(1, loader.mountedDirs.size)

            // A brand new process/Store hitting existing .ready skips extraction but mounts dir.
            val secondProcessLoader = FakeLoader()
            val secondProcessStore = CompressedNativeBundle.Store(
                rootDirProvider = { root },
                loader = secondProcessLoader,
                extractToDir = { _, _, _, _ ->
                    error("must not re-extract on intact ready bundle")
                },
            )
            val reopened = secondProcessStore.mount(
                assets = dummyAssets,
                bundleId = "qnn",
                version = "2.53.0-ort2.9.0",
                assetPath = "inference/qnn/qnn.tar.zst",
                requiredFiles = listOf("libalpha.so", "libbeta.so"),
            )
            assertEquals(listOf(reopened.directory.canonicalPath), secondProcessLoader.mountedDirs)
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun recoversFromMissingWritableNonReadableOrEmptyFile() {
        val root = Files.createTempDirectory("compressed-bundle-recover-").toFile()
        try {
            val extractCount = AtomicInteger(0)
            val loader = FakeLoader()
            val store = CompressedNativeBundle.Store(
                rootDirProvider = { root },
                loader = loader,
                extractToDir = { _, _, destDir, _ ->
                    extractCount.incrementAndGet()
                    writeReadOnly(destDir, "libalpha.so", "alpha")
                    writeReadOnly(destDir, "libbeta.so", "beta")
                    listOf("libalpha.so", "libbeta.so")
                },
            )
            val mountBundle = {
                store.mount(
                    assets = dummyAssets,
                    bundleId = "qnn",
                    version = "2.53.0-ort2.9.0",
                    assetPath = "inference/qnn/qnn.tar.zst",
                    requiredFiles = listOf("libalpha.so", "libbeta.so"),
                )
            }

            val dir = mountBundle().directory
            val alphaFile = File(dir, "libalpha.so")
            val betaFile = File(dir, "libbeta.so")
            assertEquals(1, extractCount.get())

            // Missing required file triggers clean re-extraction.
            assertTrue(alphaFile.delete())
            assertEquals(dir, mountBundle().directory)
            assertEquals(2, extractCount.get())
            assertMode0400(alphaFile)

            // Any POSIX write bit (owner/group/other) or missing OWNER_READ invalidates fast path.
            val badModes = listOf(
                setOf(PosixFilePermission.OWNER_READ, PosixFilePermission.OWNER_WRITE),
                setOf(PosixFilePermission.OWNER_READ, PosixFilePermission.GROUP_WRITE),
                setOf(PosixFilePermission.OWNER_READ, PosixFilePermission.OTHERS_WRITE),
                emptySet(),
            )
            var expectedExtracts = 2
            for (badMode in badModes) {
                Files.setPosixFilePermissions(alphaFile.toPath(), badMode)
                assertEquals(dir, mountBundle().directory)
                expectedExtracts += 1
                assertEquals(expectedExtracts, extractCount.get())
                assertMode0400(alphaFile)
            }

            // Zero-length read-only file invalidates fast path too.
            Files.setPosixFilePermissions(
                betaFile.toPath(),
                setOf(PosixFilePermission.OWNER_READ, PosixFilePermission.OWNER_WRITE),
            )
            betaFile.writeBytes(ByteArray(0))
            Files.setPosixFilePermissions(betaFile.toPath(), setOf(PosixFilePermission.OWNER_READ))
            assertEquals(dir, mountBundle().directory)
            assertEquals(expectedExtracts + 1, extractCount.get())
            assertTrue(betaFile.length() > 0L)
            assertMode0400(betaFile)
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun rejectsEmptyOrWritableExtractionAndRetriesAfterLoaderFailure() {
        val root = Files.createTempDirectory("compressed-bundle-retry-").toFile()
        try {
            var mode = 0
            var failMount = true
            val loader = object : CompressedNativeBundle.LoaderBackend {
                val mountedDirs = CopyOnWriteArrayList<String>()

                override fun ensureMounted(directory: File) {
                    if (failMount) {
                        throw IOException("simulated loader mount failure")
                    }
                    mountedDirs.add(directory.canonicalPath)
                }

                override fun loadLibrary(shortName: String) = Unit
            }
            val store = CompressedNativeBundle.Store(
                rootDirProvider = { root },
                loader = loader,
                extractToDir = { _, _, destDir, _ ->
                    when (mode) {
                        0 -> emptyList()

                        1 -> {
                            File(destDir, "liba.so").writeText("writable")
                            listOf("liba.so")
                        }

                        else -> {
                            writeReadOnly(destDir, "liba.so", "ok")
                            listOf("liba.so")
                        }
                    }
                },
            )

            assertThrows(IOException::class.java) {
                store.mount(dummyAssets, "qnn", "1.0", "a.tar.zst", listOf("liba.so"))
            }
            mode = 1
            assertThrows(IOException::class.java) {
                store.mount(dummyAssets, "qnn", "1.0", "a.tar.zst", listOf("liba.so"))
            }
            assertFalse(File(File(File(root, "qnn"), "1.0"), ".ready").exists())

            // Valid extraction persists .ready, then loader failure can retry without re-extracting.
            mode = 2
            assertThrows(IOException::class.java) {
                store.mount(dummyAssets, "qnn", "1.0", "a.tar.zst", listOf("liba.so"))
            }
            failMount = false
            val mounted = store.mount(dummyAssets, "qnn", "1.0", "a.tar.zst", listOf("liba.so"))
            assertEquals(listOf(mounted.directory.canonicalPath), loader.mountedDirs)
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun prunesStaleSiblingVersionWithReadOnlyFilesBeforeExtractingNewVersion() {
        val root = Files.createTempDirectory("compressed-bundle-prune-").toFile()
        try {
            val loader = FakeLoader()
            val sawOldDirDeletedBeforeExtract = AtomicInteger(0)
            val oldVersionDir = File(File(root, "qnn"), "2.50.0").apply { mkdirs() }
            writeReadOnly(oldVersionDir, "libold.so", "stale")

            val store = CompressedNativeBundle.Store(
                rootDirProvider = { root },
                loader = loader,
                extractToDir = { _, _, destDir, _ ->
                    if (!oldVersionDir.exists()) {
                        sawOldDirDeletedBeforeExtract.incrementAndGet()
                    }
                    writeReadOnly(destDir, "libnew.so", "fresh")
                    listOf("libnew.so")
                },
            )

            val mounted = store.mount(
                assets = dummyAssets,
                bundleId = "qnn",
                version = "2.53.0-ort2.9.0",
                assetPath = "inference/qnn/qnn.tar.zst",
                requiredFiles = listOf("libnew.so"),
            )
            assertEquals(1, sawOldDirDeletedBeforeExtract.get())
            assertFalse(oldVersionDir.exists())
            assertTrue(mounted.file("libnew.so").isFile)
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun failedReextractInvalidatesReadyMarkerAndLeavesNoStaleReadyState() {
        val root = Files.createTempDirectory("compressed-bundle-fail-").toFile()
        try {
            val loader = FakeLoader()
            var shouldFail = false
            val store = CompressedNativeBundle.Store(
                rootDirProvider = { root },
                loader = loader,
                extractToDir = { _, _, destDir, _ ->
                    if (shouldFail) {
                        throw IOException("simulated crash mid-extract")
                    }
                    writeReadOnly(destDir, "liba.so", "payload")
                    listOf("liba.so")
                },
            )

            val initial = store.mount(
                assets = dummyAssets,
                bundleId = "qnn",
                version = "1.0",
                assetPath = "a.tar.zst",
                requiredFiles = listOf("liba.so"),
            )
            assertTrue(File(initial.directory, ".ready").isFile)

            // Corrupt liba.so and fail extraction -> .ready must be removed before extract throws.
            assertTrue(File(initial.directory, "liba.so").delete())
            shouldFail = true
            assertThrows(IOException::class.java) {
                store.mount(
                    assets = dummyAssets,
                    bundleId = "qnn",
                    version = "1.0",
                    assetPath = "a.tar.zst",
                    requiredFiles = listOf("liba.so"),
                )
            }
            assertFalse(File(initial.directory, ".ready").exists())
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun concurrentMountsExtractExactlyOnce() {
        val root = Files.createTempDirectory("compressed-bundle-conc-").toFile()
        val pool = Executors.newFixedThreadPool(4)
        try {
            val extractCount = AtomicInteger(0)
            val loader = FakeLoader()
            val store = CompressedNativeBundle.Store(
                rootDirProvider = { root },
                loader = loader,
                extractToDir = { _, _, destDir, _ ->
                    extractCount.incrementAndGet()
                    writeReadOnly(destDir, "liba.so", "concurrent")
                    listOf("liba.so")
                },
            )

            val startGate = CountDownLatch(1)
            val tasks = (0 until 4).map {
                pool.submit(
                    Callable {
                        startGate.await()
                        store.mount(
                            assets = dummyAssets,
                            bundleId = "qnn",
                            version = "2.53.0",
                            assetPath = "qnn.tar.zst",
                            requiredFiles = listOf("liba.so"),
                        )
                    },
                )
            }
            startGate.countDown()
            val dirs = tasks.map { it.get().directory.canonicalPath }.toSet()
            assertEquals(1, dirs.size)
            assertEquals(1, extractCount.get())
            assertEquals(1, loader.mountedDirs.size)
        } finally {
            pool.shutdownNow()
            root.deleteRecursively()
        }
    }

    @Test
    fun rejectsUnsafeBundleInputsAndShortNames() {
        val root = Files.createTempDirectory("compressed-bundle-invalid-").toFile()
        try {
            val loader = FakeLoader()
            val store = CompressedNativeBundle.Store(
                rootDirProvider = { root },
                loader = loader,
                extractToDir = { _, _, destDir, _ ->
                    writeReadOnly(destDir, "liba.so", "ok")
                    listOf("liba.so")
                },
            )

            assertThrows(IllegalArgumentException::class.java) {
                store.mount(dummyAssets, "../bad", "1.0", "a.tar.zst", listOf("liba.so"))
            }
            assertThrows(IllegalArgumentException::class.java) {
                store.mount(dummyAssets, "qnn", "", "a.tar.zst", listOf("liba.so"))
            }
            assertThrows(IllegalArgumentException::class.java) {
                store.mount(dummyAssets, "qnn", "1.0", "a.tar.zst", emptyList())
            }
            assertThrows(IllegalArgumentException::class.java) {
                store.mount(dummyAssets, "qnn", "1.0", "a.tar.zst", listOf(".ready"))
            }
            assertThrows(IllegalArgumentException::class.java) {
                store.mount(dummyAssets, "qnn", "1.0", "a.tar.zst", listOf(".ready.new"))
            }
            assertThrows(IllegalArgumentException::class.java) {
                store.mount(dummyAssets, "qnn", "1.0", "a.tar.zst", listOf(".ready.bak"))
            }
            assertThrows(IllegalArgumentException::class.java) {
                store.mount(dummyAssets, "qnn", "1.0", "a.tar.zst", listOf("sub/liba.so"))
            }

            val mounted = store.mount(dummyAssets, "qnn", "1.0", "a.tar.zst", listOf("liba.so"))
            assertThrows(IllegalArgumentException::class.java) {
                mounted.loadLibrary("liba.so")
            }
            assertThrows(IllegalArgumentException::class.java) {
                mounted.loadLibrary("dir/a")
            }
            assertThrows(IOException::class.java) {
                mounted.file("missing.so")
            }
        } finally {
            root.deleteRecursively()
        }
    }
}

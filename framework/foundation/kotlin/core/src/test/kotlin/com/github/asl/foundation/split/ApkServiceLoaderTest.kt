package com.github.asl.foundation.split

import java.io.ByteArrayInputStream
import java.io.IOException
import java.io.InputStream
import java.util.ServiceConfigurationError
import java.util.concurrent.atomic.AtomicBoolean
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class ApkServiceLoaderTest {
    interface SampleSpi {
        val name: String
    }

    class AlphaProvider : SampleSpi {
        override val name: String = "alpha"

        init {
            instantiations += name
        }
    }

    class BetaProvider : SampleSpi {
        override val name: String = "beta"

        init {
            instantiations += name
        }
    }

    class GammaProvider : SampleSpi {
        override val name: String = "gamma"

        init {
            instantiations += name
        }
    }

    private class PrivateProvider : SampleSpi {
        override val name: String = "private"
    }

    class NotImplementingSpi

    @Before
    fun resetCounts() {
        instantiations.clear()
    }

    @Test
    fun mergesMetaInfAndSplitAssetsInDeterministicOrderAndDeduplicates() {
        val alpha = AlphaProvider::class.java.name
        val beta = BetaProvider::class.java.name
        val gamma = GammaProvider::class.java.name

        val splitEntries = mapOf(
            "graphics" to "# comment\n  $beta  # inline comment\n$alpha\n",
            "audio" to "\n$gamma\n$alpha\n",
        )

        val loaded = ApkServiceLoader.loadFromSources(
            service = SampleSpi::class.java,
            classLoader = SampleSpi::class.java.classLoader!!,
            metaInfStreams = { listOf(streamOf("# base entry\n$alpha\n")) },
            // Intentionally unsorted to verify deterministic module sorting.
            splitModules = { listOf("graphics", "audio", "empty") },
            openSplitStream = { module, _ -> splitEntries[module]?.let(::streamOf) },
        )

        assertEquals(listOf("alpha", "gamma", "beta"), loaded.map { it.name })
        assertEquals(listOf("alpha", "gamma", "beta"), instantiations)
    }

    @Test
    fun loadsSplitOnlyServiceWithoutMetaInf() {
        val beta = BetaProvider::class.java.name

        val loaded = ApkServiceLoader.loadFromSources(
            service = SampleSpi::class.java,
            classLoader = SampleSpi::class.java.classLoader!!,
            metaInfStreams = { emptyList() },
            splitModules = { listOf("graphics") },
            openSplitStream = { module, serviceName ->
                if (module == "graphics" && serviceName == SampleSpi::class.java.name) {
                    streamOf(beta)
                } else {
                    null
                }
            },
        )

        assertEquals(listOf("beta"), loaded.map { it.name })
    }

    @Test
    fun failsBeforeInstantiatingAnyProviderWhenEntryIsInvalid() {
        val alpha = AlphaProvider::class.java.name
        val privateName = PrivateProvider::class.java.name
        val wrongType = NotImplementingSpi::class.java.name

        assertThrows(ServiceConfigurationError::class.java) {
            ApkServiceLoader.loadFromSources(
                service = SampleSpi::class.java,
                classLoader = SampleSpi::class.java.classLoader!!,
                metaInfStreams = { listOf(streamOf("$alpha\n$privateName\n")) },
                splitModules = { emptyList() },
                openSplitStream = { _, _ -> null },
            )
        }
        assertEquals(emptyList<String>(), instantiations)

        assertThrows(ServiceConfigurationError::class.java) {
            ApkServiceLoader.loadFromSources(
                service = SampleSpi::class.java,
                classLoader = SampleSpi::class.java.classLoader!!,
                metaInfStreams = { listOf(streamOf("$alpha\n$wrongType\n")) },
                splitModules = { emptyList() },
                openSplitStream = { _, _ -> null },
            )
        }
        assertEquals(emptyList<String>(), instantiations)
    }

    @Test
    fun skipsPendingUnloadedSplitProviderOnlyDuringHotInstallWindow() {
        val alpha = AlphaProvider::class.java.name
        val beta = BetaProvider::class.java.name
        val missingSplit = "com.example.unloaded.PendingSplitProvider"

        val splitEntries = mapOf(
            "audio" to "$missingSplit\n",
            "graphics" to "$beta\n",
        )

        // During hot-install window (ClassLoader lags freshPackageContext): skip missing Split-only
        // class instead of failing already-installed Splits.
        val loaded = ApkServiceLoader.loadFromSources(
            service = SampleSpi::class.java,
            classLoader = SampleSpi::class.java.classLoader!!,
            metaInfStreams = { listOf(streamOf("$alpha\n")) },
            splitModules = { listOf("audio", "graphics") },
            openSplitStream = { module, _ -> splitEntries[module]?.let(::streamOf) },
            skipUnloadedSplitProviders = true,
        )
        assertEquals(listOf("alpha", "beta"), loaded.map { it.name })

        // In steady state (skipUnloadedSplitProviders = false), missing Split class must fail fast.
        instantiations.clear()
        assertThrows(ServiceConfigurationError::class.java) {
            ApkServiceLoader.loadFromSources(
                service = SampleSpi::class.java,
                classLoader = SampleSpi::class.java.classLoader!!,
                metaInfStreams = { listOf(streamOf("$alpha\n")) },
                splitModules = { listOf("audio", "graphics") },
                openSplitStream = { module, _ -> splitEntries[module]?.let(::streamOf) },
                skipUnloadedSplitProviders = false,
            )
        }
        assertEquals(emptyList<String>(), instantiations)

        // Missing META-INF provider or non-ClassNotFoundException Split error must still fail fast.
        assertThrows(ServiceConfigurationError::class.java) {
            ApkServiceLoader.loadFromSources(
                service = SampleSpi::class.java,
                classLoader = SampleSpi::class.java.classLoader!!,
                metaInfStreams = { listOf(streamOf("$missingSplit\n")) },
                splitModules = { emptyList() },
                openSplitStream = { _, _ -> null },
                skipUnloadedSplitProviders = true,
            )
        }
        assertThrows(ServiceConfigurationError::class.java) {
            ApkServiceLoader.loadFromSources(
                service = SampleSpi::class.java,
                classLoader = SampleSpi::class.java.classLoader!!,
                metaInfStreams = { emptyList() },
                splitModules = { listOf("broken") },
                openSplitStream = { _, _ -> streamOf("${PrivateProvider::class.java.name}\n") },
                skipUnloadedSplitProviders = true,
            )
        }
    }

    @Test
    fun closesRemainingMetaInfStreamsWhenReadingEarlierStreamFails() {
        val secondClosed = AtomicBoolean(false)
        val failingFirst = object : InputStream() {
            override fun read(): Int = throw IOException("simulated read failure")
        }
        val trackedSecond = object : InputStream() {
            override fun read(): Int = -1

            override fun close() {
                secondClosed.set(true)
            }
        }

        assertThrows(IOException::class.java) {
            ApkServiceLoader.loadFromSources(
                service = SampleSpi::class.java,
                classLoader = SampleSpi::class.java.classLoader!!,
                metaInfStreams = { listOf(failingFirst, trackedSecond) },
                splitModules = { emptyList() },
                openSplitStream = { _, _ -> null },
            )
        }
        assertTrue("Second META-INF stream must be closed on error", secondClosed.get())
    }

    private fun streamOf(content: String): InputStream =
        ByteArrayInputStream(content.toByteArray(Charsets.UTF_8))

    private companion object {
        val instantiations = mutableListOf<String>()
    }
}

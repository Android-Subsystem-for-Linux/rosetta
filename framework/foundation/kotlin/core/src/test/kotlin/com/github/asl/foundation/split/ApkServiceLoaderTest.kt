package com.github.asl.foundation.split

import java.io.ByteArrayInputStream
import java.io.InputStream
import java.util.ServiceConfigurationError
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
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

    private fun streamOf(content: String): InputStream =
        ByteArrayInputStream(content.toByteArray(Charsets.UTF_8))

    private companion object {
        val instantiations = mutableListOf<String>()
    }
}

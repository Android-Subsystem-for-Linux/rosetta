package com.github.asl.sys.core

import android.content.Context
import android.content.ContextWrapper
import com.github.asl.parcel.hosted.ContainerDriver
import com.github.asl.parcel.hosted.DriverPlan
import com.github.asl.parcel.hosted.FeatureNotInstalledException
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class ContainerDriverRegistryTest {
    private class StubDriver(
        override val id: String,
        private val planner: (String, Map<String, String>, Boolean) -> DriverPlan? =
            { _, _, _ -> null },
        private val onRemoved: (String) -> Unit = {},
    ) : ContainerDriver {
        override fun plan(
            containerId: String,
            annotations: Map<String, String>,
            isSubcontainer: Boolean,
        ): DriverPlan? = planner(containerId, annotations, isSubcontainer)

        override fun onContainerRemoved(context: Context, containerId: String) {
            onRemoved(containerId)
        }
    }

    private class FakeContext : ContextWrapper(null)

    @Test
    fun ignoresCoreAndDisabledAnnotationsWhenNoFeaturesInstalled() {
        val registry = ContainerDriverRegistry(emptyList())
        val annotations = mapOf(
            "dev.asl.sandbox.mode" to "strict",
            "dev.asl.network.mode" to "host",
            "dev.asl.allow-suid" to "true",
            "dev.asl.codec.socket" to "/data/run/codec/video",
            "dev.asl.display" to "false",
            "dev.asl.audio" to "false",
            "dev.asl.codec" to "false",
            "dev.asl.camera" to "false",
            "dev.asl.bluetooth" to "false",
            "dev.asl.tpm" to "false",
        )

        assertEquals(emptyList<DriverPlan>(), registry.planAll("cid-1", annotations))
        assertEquals(emptySet<String>(), registry.installedIds())
    }

    @Test
    fun throwsFeatureNotInstalledWhenOptionalFeatureIsExplicitlyRequested() {
        val registry = ContainerDriverRegistry(
            listOf(
                StubDriver(
                    id = "display",
                    planner = { cid, ann, _ ->
                        if (ann["dev.asl.display"] == "true") {
                            DriverPlan.PerContainer(
                                EmployeeRequest(
                                    TradeKey("display"),
                                    EmptyArgument,
                                    name = "display:$cid",
                                ),
                            )
                        } else {
                            null
                        }
                    },
                ),
            ),
        )

        // Display enabled without codec installed succeeds (codec is not explicitly requested).
        val displayOnly = registry.planAll("cid-2", mapOf("dev.asl.display" to "true"))
        assertEquals(1, displayOnly.size)

        // Explicit codec=true when codec is absent throws FeatureNotInstalledException.
        val missingCodec = assertThrows(FeatureNotInstalledException::class.java) {
            registry.planAll(
                "cid-2",
                mapOf("dev.asl.display" to "true", "dev.asl.codec" to "true"),
            )
        }
        assertEquals("codec", missingCodec.featureId)
        assertEquals("dev.asl.codec", missingCodec.annotation)
        assertTrue(missingCodec is UnsupportedOperationException)

        // Companion annotation also reports the missing feature.
        val missingTpm = assertThrows(FeatureNotInstalledException::class.java) {
            registry.planAll("cid-2", mapOf("dev.asl.tpm.name" to "workstation-1"))
        }
        assertEquals("tpm", missingTpm.featureId)
        assertEquals("dev.asl.tpm.name", missingTpm.annotation)
    }

    @Test
    fun rejectsUnknownBooleanValuesEvenWhenFeatureNotInstalled() {
        val registry = ContainerDriverRegistry(emptyList())
        assertThrows(IllegalArgumentException::class.java) {
            registry.planAll("cid-3", mapOf("dev.asl.audio" to "maybe"))
        }
    }

    @Test
    fun reloadsDriversOnSplitFingerprintChangeAndRunsBestEffortCleanup() {
        var fingerprint = "base.apk"
        var loads = 0
        val cleaned = mutableListOf<String>()
        var drivers = listOf<ContainerDriver>(
            StubDriver(
                id = "audio",
                planner = { _, ann, _ ->
                    if (ann["dev.asl.audio"] == "true") {
                        DriverPlan.SharedSingleton(TradeKey("audio"))
                    } else {
                        null
                    }
                },
                onRemoved = { cleaned += "audio:$it" },
            ),
        )
        val registry = ContainerDriverRegistry(
            fingerprintProvider = { fingerprint },
            loader = {
                loads++
                drivers
            },
        )

        assertEquals(setOf("audio"), registry.installedIds())
        assertEquals(1, loads)

        // Fingerprint unchanged uses cache.
        assertEquals(
            listOf(DriverPlan.SharedSingleton(TradeKey("audio"))),
            registry.planAll("cid-4", mapOf("dev.asl.audio" to "true"), isSubcontainer = true),
        )
        assertEquals(1, loads)

        // Installing tpm split updates fingerprint and activates cleanup + planning.
        drivers = drivers + listOf(
            StubDriver(
                id = "broken",
                onRemoved = { throw IllegalStateException("simulated cleanup failure") },
            ),
            StubDriver(
                id = "tpm",
                onRemoved = { cleaned += "tpm:$it" },
            ),
        )
        fingerprint = "base.apk\u0000split_tpm.apk"

        assertEquals(setOf("audio", "broken", "tpm"), registry.installedIds())
        assertEquals(2, loads)

        registry.onContainerRemoved(FakeContext(), "cid-4")
        assertEquals(listOf("audio:cid-4", "tpm:cid-4"), cleaned)
    }
}

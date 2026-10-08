package com.github.rosetta.ksp

import com.github.rosetta.ksp.RosettaProcessProcessor.Companion.ProcessGroup
import com.github.rosetta.ksp.RosettaProcessProcessor.Companion.processGroupConflict
import com.github.rosetta.ksp.RosettaProcessProcessor.Companion.processManifest
import java.io.ByteArrayInputStream
import javax.xml.parsers.DocumentBuilderFactory
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull

class ProcessManifestTest {
    @Test
    fun bothGroupsRemainInOneManifestWithTheirOwnUidPolicy() {
        val groups = listOf(
            ProcessGroup(
                "com.github.rosetta.processes",
                "SystemServiceGroup",
                128,
                "system",
                false,
            ),
            ProcessGroup(
                "com.github.rosetta.processes",
                "SandboxServiceGroup",
                512,
                "sandbox",
                true,
            ),
        )
        val factory = DocumentBuilderFactory.newInstance().apply { isNamespaceAware = true }
        val document = factory.newDocumentBuilder().parse(
            ByteArrayInputStream(processManifest(groups).toByteArray()),
        )
        val services = document.getElementsByTagName("service")
        assertEquals(640, services.length)
        val counts = mutableMapOf(false to 0, true to 0)
        val names = mutableSetOf<String>()
        val namespace = "http://schemas.android.com/apk/res/android"
        for (index in 0 until services.length) {
            val element = services.item(index) as org.w3c.dom.Element
            val isolated = element.getAttributeNS(namespace, "isolatedProcess").toBooleanStrict()
            val process = element.getAttributeNS(namespace, "process")
            assertEquals(
                if (isolated) ":sandbox" else ":system",
                process.takeWhile {
                    !it.isDigit()
                },
            )
            assertEquals("false", element.getAttributeNS(namespace, "exported"))
            assertEquals("", element.getAttributeNS(namespace, "foregroundServiceType"))
            names.add(element.getAttributeNS(namespace, "name"))
            counts[isolated] = counts.getValue(isolated) + 1
        }
        assertEquals(640, names.size)
        assertEquals(mapOf(false to 128, true to 512), counts)
        assertEquals(processManifest(groups), processManifest(groups.reversed()))
    }

    @Test
    fun overlappingExpandedProcessNamesAndOutputFilesAreRejected() {
        val first = ProcessGroup("app", "FirstGroup", 20, "system", false)
        assertNotNull(
            processGroupConflict(
                listOf(first, ProcessGroup("app", "SecondGroup", 1, "system1", true)),
            ),
        )
        assertNotNull(processGroupConflict(listOf(first, first.copy(prefix = "sandbox"))))
        assertNull(
            processGroupConflict(
                listOf(
                    first,
                    first.copy(group = "SecondGroup", prefix = "sandbox", isolated = true),
                ),
            ),
        )
    }
}

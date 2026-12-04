package com.github.rosetta.worker.ksp

import com.github.rosetta.worker.ksp.RosettaProcessProcessor.Companion.ProcessGroup
import com.github.rosetta.worker.ksp.RosettaProcessProcessor.Companion.processGroupConflict
import com.github.rosetta.worker.ksp.RosettaProcessProcessor.Companion.processManifest
import java.io.ByteArrayInputStream
import javax.xml.parsers.DocumentBuilderFactory
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull

class ProcessManifestTest {
    @Test
    fun workerComponentsShareOneOrdinaryProcessPool() {
        val group = ProcessGroup("com.github.rosetta.worker", "WorkerServiceGroup", 512, "worker")
        val factory = DocumentBuilderFactory.newInstance().apply { isNamespaceAware = true }
        val document = factory.newDocumentBuilder().parse(
            ByteArrayInputStream(processManifest(listOf(group)).toByteArray()),
        )
        val services = document.getElementsByTagName("service")
        val namespace = "http://schemas.android.com/apk/res/android"
        assertEquals(512, services.length)
        val names = mutableSetOf<String>()
        for (index in 0 until services.length) {
            val element = services.item(index) as org.w3c.dom.Element
            assertEquals(":worker$index", element.getAttributeNS(namespace, "process"))
            assertEquals("false", element.getAttributeNS(namespace, "exported"))
            assertEquals("", element.getAttributeNS(namespace, "isolatedProcess"))
            assertEquals("", element.getAttributeNS(namespace, "foregroundServiceType"))
            names.add(element.getAttributeNS(namespace, "name"))
        }
        assertEquals(512, names.size)
    }

    @Test
    fun overlappingProcessNamesAndOutputFilesAreRejected() {
        val first = ProcessGroup("app", "FirstGroup", 20, "worker")
        val separate = first.copy(group = "SecondGroup", prefix = "helper")
        assertNotNull(
            processGroupConflict(listOf(first, ProcessGroup("app", "SecondGroup", 1, "worker1"))),
        )
        assertNotNull(processGroupConflict(listOf(first, first.copy(prefix = "helper"))))
        assertNull(processGroupConflict(listOf(first, separate)))
        assertEquals(
            processManifest(listOf(first, separate)),
            processManifest(listOf(separate, first)),
        )
    }
}

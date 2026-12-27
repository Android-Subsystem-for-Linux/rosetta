package com.github.asl.sys.graphics

import org.junit.Assert.assertEquals
import org.junit.Test

class GraphicsSocketsTest {
    @Test
    fun employeeNameCandidatesUsesPlainContainerIdByDefault() {
        assertEquals(
            listOf("graphics:abc123"),
            GraphicsSockets.employeeNameCandidates("abc123"),
        )
    }

    @Test
    fun employeeNameCandidatesPrependsExplicitPrefixes() {
        assertEquals(
            listOf("graphics:moby:abc123", "graphics:abc123"),
            GraphicsSockets.employeeNameCandidates("abc123", prefixes = listOf("moby:")),
        )
    }

    @Test
    fun containerIdFromEmployeeNameStripsOnlyDeclaredPrefixes() {
        assertEquals(
            "moby:abc123",
            GraphicsSockets.containerIdFromEmployeeName("graphics:moby:abc123"),
        )
        assertEquals(
            "abc123",
            GraphicsSockets.containerIdFromEmployeeName(
                "graphics:moby:abc123",
                prefixes = listOf("moby:"),
            ),
        )
        assertEquals(
            "abc123",
            GraphicsSockets.containerIdFromEmployeeName(
                "graphics:abc123",
                prefixes = listOf("moby:"),
            ),
        )
    }
}

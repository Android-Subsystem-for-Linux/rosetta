package buildtools.common

import org.junit.Assert.assertEquals
import org.junit.Test

class BridgeSupportTest {
    @Test
    fun escapeXmlEscapesSpecialCharacters() {
        assertEquals(
            "&lt;a attr=&quot;1&amp;2&quot;&gt;",
            BridgeSupport.escapeXml("<a attr=\"1&2\">"),
        )
    }

    @Test
    fun parseServiceEntriesStripsCommentsAndBlankLines() {
        val raw = "# header\n  com.example.ImplA  # trailing\n\ncom.example.ImplB\n   \n"
        assertEquals(
            listOf("com.example.ImplA", "com.example.ImplB"),
            BridgeSupport.parseServiceEntries(raw),
        )
    }
}

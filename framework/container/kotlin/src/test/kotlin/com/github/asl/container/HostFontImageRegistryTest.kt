package com.github.asl.container

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class HostFontImageRegistryTest {
    private class StubFontImage(override val id: String, override val imageName: String) :
        HostFontImage

    @Test
    fun encodesSortedProvidersAsJson() {
        val registry = HostFontImageRegistry(
            listOf(
                StubFontImage("z-extra", "features/extra-fonts.erofs"),
                StubFontImage("bundled", "fonts.erofs"),
            ),
        )

        assertEquals(listOf("bundled", "z-extra"), registry.list().map { it.id })
        assertEquals(
            """[{"id":"bundled","image_name":"fonts.erofs"},""" +
                """{"id":"z-extra","image_name":"features/extra-fonts.erofs"}]""",
            registry.encodeJson(),
        )
    }

    @Test
    fun encodesEmptyRegistryAsEmptyJsonArray() {
        val registry = HostFontImageRegistry(emptyList())
        assertEquals("[]", registry.encodeJson())
    }

    @Test
    fun rejectsInvalidIdsImageNamesAndDuplicates() {
        for (badId in listOf("", ".", "..", "a/b", "has space", "bad\u0000id")) {
            assertThrows(IllegalArgumentException::class.java) {
                HostFontImageRegistry(listOf(StubFontImage(badId, "fonts.erofs")))
            }
        }
        for (badAsset in listOf(
            "",
            ".erofs",
            "fonts.bin",
            "/fonts.erofs",
            "../fonts.erofs",
            "a/../b.erofs",
            "a.b/c.erofs",
            "a/b.c.erofs",
            "a//b.erofs",
        )) {
            assertThrows(IllegalArgumentException::class.java) {
                HostFontImageRegistry(listOf(StubFontImage("bundled", badAsset)))
            }
        }
        assertThrows(IllegalStateException::class.java) {
            HostFontImageRegistry(
                listOf(
                    StubFontImage("bundled", "fonts.erofs"),
                    StubFontImage("bundled", "other.erofs"),
                ),
            )
        }
    }

    @Test
    fun reloadsProvidersWhenSplitFingerprintChanges() {
        var fingerprint = "base.apk"
        var loads = 0
        var images = listOf<HostFontImage>(StubFontImage("bundled", "fonts.erofs"))
        val registry = HostFontImageRegistry(
            fingerprintProvider = { fingerprint },
            loader = {
                loads++
                images
            },
        )

        assertEquals("""[{"id":"bundled","image_name":"fonts.erofs"}]""", registry.encodeJson())
        assertEquals(1, loads)

        assertEquals("""[{"id":"bundled","image_name":"fonts.erofs"}]""", registry.encodeJson())
        assertEquals(1, loads)

        images = images + StubFontImage("cjk", "features/cjk-fonts.erofs")
        fingerprint = "base.apk\u0000split_cjk.apk"

        assertEquals(listOf("bundled", "cjk"), registry.list().map { it.id })
        assertEquals(2, loads)
    }
}

package com.github.asl.rosetta.dashboard

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class DashboardAssetInterceptorTest {
    @Test
    fun normalizeAssetPathRejectsTraversalAndNul() {
        assertEquals("", DashboardAssetInterceptor.normalizeAssetPath("/"))
        assertEquals(
            "_app/immutable/entry/app.js",
            DashboardAssetInterceptor.normalizeAssetPath("/_app/immutable/entry/app.js"),
        )
        assertEquals("containers", DashboardAssetInterceptor.normalizeAssetPath("/containers/"))
        assertNull(DashboardAssetInterceptor.normalizeAssetPath("/../secret"))
        assertNull(DashboardAssetInterceptor.normalizeAssetPath("/_app/./app.js"))
        assertNull(DashboardAssetInterceptor.normalizeAssetPath("/webui/a\u0000b"))
    }

    @Test
    fun classifiesApiAndAppAssetPrefixes() {
        assertTrue(DashboardAssetInterceptor.isApiPath("/api"))
        assertTrue(DashboardAssetInterceptor.isApiPath("/api/health"))
        assertFalse(DashboardAssetInterceptor.isApiPath("/api-docs"))
        assertFalse(DashboardAssetInterceptor.isApiPath("/containers"))

        assertTrue(DashboardAssetInterceptor.isAppAssetPath("_app"))
        assertTrue(DashboardAssetInterceptor.isAppAssetPath("_app/immutable/foo.js"))
        assertFalse(DashboardAssetInterceptor.isAppAssetPath("_appinfo"))
    }

    @Test
    fun mapsExpectedMimeTypesAndEncodings() {
        val js = DashboardAssetInterceptor.mimeSpecFor("_app/app.js")
        assertEquals("text/javascript", js.mediaType)
        assertEquals("UTF-8", js.encoding)

        val mjs = DashboardAssetInterceptor.mimeSpecFor("worker.mjs")
        assertEquals("text/javascript", mjs.mediaType)
        assertEquals("UTF-8", mjs.encoding)

        val css = DashboardAssetInterceptor.mimeSpecFor("style.css")
        assertEquals("text/css", css.mediaType)
        assertEquals("UTF-8", css.encoding)

        val html = DashboardAssetInterceptor.mimeSpecFor("index.html")
        assertEquals("text/html", html.mediaType)
        assertEquals("UTF-8", html.encoding)

        val manifest = DashboardAssetInterceptor.mimeSpecFor("site.webmanifest")
        assertEquals("application/json", manifest.mediaType)
        assertEquals("UTF-8", manifest.encoding)

        val svg = DashboardAssetInterceptor.mimeSpecFor("logo.svg")
        assertEquals("image/svg+xml", svg.mediaType)
        assertEquals("UTF-8", svg.encoding)

        val wasm = DashboardAssetInterceptor.mimeSpecFor("module.wasm")
        assertEquals("application/wasm", wasm.mediaType)
        assertNull(wasm.encoding)

        val woff2 = DashboardAssetInterceptor.mimeSpecFor("font.woff2")
        assertEquals("font/woff2", woff2.mediaType)
        assertNull(woff2.encoding)

        val ttf = DashboardAssetInterceptor.mimeSpecFor("font.ttf")
        assertEquals("font/ttf", ttf.mediaType)
        assertNull(ttf.encoding)

        val txt = DashboardAssetInterceptor.mimeSpecFor("robots.txt")
        assertEquals("text/plain", txt.mediaType)
        assertEquals("UTF-8", txt.encoding)

        val webp = DashboardAssetInterceptor.mimeSpecFor("pic.WEBP")
        assertEquals("image/webp", webp.mediaType)
        assertNull(webp.encoding)

        val avif = DashboardAssetInterceptor.mimeSpecFor("pic.avif")
        assertEquals("image/avif", avif.mediaType)
        assertNull(avif.encoding)

        val png = DashboardAssetInterceptor.mimeSpecFor("pic.png")
        assertEquals("image/png", png.mediaType)
        assertNull(png.encoding)

        val ico = DashboardAssetInterceptor.mimeSpecFor("favicon.ico")
        assertEquals("image/x-icon", ico.mediaType)
        assertNull(ico.encoding)
    }
}

package com.github.asl.grpcjsb.webview

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class WebViewBridgeHelpersTest {
    @Test
    fun originPolicyMatchesExactDefaultPortsWildcardsAndRejectsInvalidRules() {
        val exact = WebViewOriginPolicy.of("http://127.0.0.1:3552", "https://Example.COM")
        assertTrue(exact.matches("http", "127.0.0.1", 3552))
        assertFalse(exact.matches("http", "127.0.0.1", 3553))
        assertFalse(exact.matches("https", "127.0.0.1", 3552))
        assertTrue(exact.matches("https", "example.com", -1))
        assertTrue(exact.matches("https", "example.com", 443))
        assertFalse(exact.matches("http", "example.com", 80))

        val wildcard = WebViewOriginPolicy.of("https://*.example.com")
        assertTrue(wildcard.matches("https", "app.example.com", 443))
        assertTrue(wildcard.matches("https", "a.b.example.com", -1))
        assertFalse(wildcard.matches("https", "example.com", 443))
        assertFalse(wildcard.matches("https", "evil-example.com", 443))

        val allowAll = WebViewOriginPolicy.of("*")
        assertTrue(allowAll.matches("http", "localhost", 8080))
        assertFalse(allowAll.matches(null, "localhost", 8080))

        assertThrows(IllegalArgumentException::class.java) {
            WebViewOriginPolicy.fromRules(emptySet())
        }
        assertThrows(IllegalArgumentException::class.java) {
            WebViewOriginPolicy.of("http://127.0.0.1:3552/path")
        }
    }

    @Test
    fun htmlScriptInjectorSplicesScriptsAfterHeadAndSanitizesHeaders() {
        val html =
            "<!doctype html><html><HEAD lang=\"en\"><title>Hi</title></HEAD><body></body></html>"
        val injected = WebViewHtmlScriptInjector.injectScriptsIntoHead(
            html,
            listOf("window.a=1;", "window.b=2;"),
        )
        assertEquals(
            "<!doctype html><html><HEAD lang=\"en\">" +
                "<script>window.a=1;\nwindow.b=2;</script>" +
                "<title>Hi</title></HEAD><body></body></html>",
            injected,
        )

        val reqHeaders = WebViewHtmlScriptInjector.sanitizeRequestHeaders(
            rawHeaders = mapOf(
                "Accept" to "text/html",
                "Accept-Encoding" to "gzip, br",
                "If-None-Match" to "\"etag\"",
            ),
            cookieHeader = "sid=abc",
        )
        assertEquals("text/html", reqHeaders["Accept"])
        assertEquals("identity", reqHeaders["Accept-Encoding"])
        assertEquals("sid=abc", reqHeaders["Cookie"])
        assertFalse(reqHeaders.containsKey("If-None-Match"))

        val respHeaders = WebViewHtmlScriptInjector.filterResponseHeaders(
            mapOf(
                "Content-Length" to listOf("123"),
                "Set-Cookie" to listOf("a=1"),
                "Cache-Control" to listOf("public"),
                "X-Custom" to listOf("v1", "v2"),
            ),
        )
        assertEquals(mapOf("X-Custom" to "v1, v2", "Cache-Control" to "no-store"), respHeaders)
    }

    @Test
    fun htmlScriptInjectorSkipsCommentedHeadAndParsesCharset() {
        val html = "<!-- <head> --><!doctype html><html><head><title>Hi</title></head></html>"
        val injected = WebViewHtmlScriptInjector.injectScriptsIntoHead(html, listOf("window.x=1;"))
        assertEquals(
            "<!-- <head> --><!doctype html><html><head><script>window.x=1;</script>" +
                "<title>Hi</title></head></html>",
            injected,
        )
        assertEquals(
            Charsets.ISO_8859_1,
            WebViewHtmlScriptInjector.parseCharset("text/html; charset=\"ISO-8859-1\""),
        )
        assertEquals(
            Charsets.UTF_8,
            WebViewHtmlScriptInjector.parseCharset("text/html; charset=no-such-charset"),
        )
        assertEquals(Charsets.UTF_8, WebViewHtmlScriptInjector.parseCharset("text/html"))
    }
}

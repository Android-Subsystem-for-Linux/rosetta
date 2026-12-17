package com.github.asl.rosetta.dashboard

import android.content.ContextWrapper
import android.webkit.WebView
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DashboardBrowserPauseTest {
    private class RecordingWebView : WebView(object : ContextWrapper(null) {}) {
        val events = mutableListOf<String>()

        override fun onPause() {
            events += "onPause"
        }

        override fun pauseTimers() {
            events += "pauseTimers"
        }

        override fun resumeTimers() {
            events += "resumeTimers"
        }

        override fun onResume() {
            events += "onResume"
        }
    }

    @Test
    fun applyPauseIsIdempotentAndPreservesLifecycleOrdering() {
        val applier = DashboardBrowser.PauseApplier()
        val webView = RecordingWebView()

        assertFalse(applier.isViewPaused)

        // Resuming while already active is a no-op.
        applier.apply(paused = false, target = webView)
        assertEquals(emptyList<String>(), webView.events)

        // Pausing stops rendering before suspending JS timers, and repeated pause is ignored.
        applier.apply(paused = true, target = webView)
        applier.apply(paused = true, target = webView)
        assertTrue(applier.isViewPaused)
        assertEquals(listOf("onPause", "pauseTimers"), webView.events)

        // Resuming restarts JS timers before resuming rendering, and repeated resume is ignored.
        applier.apply(paused = false, target = webView)
        applier.apply(paused = false, target = webView)
        assertFalse(applier.isViewPaused)
        assertEquals(
            listOf("onPause", "pauseTimers", "resumeTimers", "onResume"),
            webView.events,
        )
    }

    @Test
    fun replacementViewInheritsPausedStateOnlyWhenPaused() {
        val applier = DashboardBrowser.PauseApplier()
        val activeReplacement = RecordingWebView()

        applier.apply(paused = false, target = activeReplacement)
        assertEquals(emptyList<String>(), activeReplacement.events)
        assertFalse(applier.isViewPaused)

        applier.clear(activeReplacement)
        val pausedReplacement = RecordingWebView()
        applier.apply(paused = true, target = pausedReplacement)
        assertTrue(applier.isViewPaused)
        assertEquals(listOf("onPause", "pauseTimers"), pausedReplacement.events)

        applier.apply(paused = false, target = pausedReplacement)
        assertFalse(applier.isViewPaused)
        assertEquals(
            listOf("onPause", "pauseTimers", "resumeTimers", "onResume"),
            pausedReplacement.events,
        )
    }
}

package com.github.rosetta.app.dashboard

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
    fun setPausedIsIdempotentAndPreservesLifecycleOrdering() {
        val state = DashboardBrowser.PauseState()
        val webView = RecordingWebView()

        assertFalse(state.isPaused)

        // Resuming while already active is a no-op.
        state.setPaused(false, webView)
        assertEquals(emptyList<String>(), webView.events)

        // Pausing stops rendering before suspending JS timers, and repeated pause is ignored.
        state.setPaused(true, webView)
        state.setPaused(true, webView)
        assertTrue(state.isPaused)
        assertEquals(listOf("onPause", "pauseTimers"), webView.events)

        // Resuming restarts JS timers before resuming rendering, and repeated resume is ignored.
        state.setPaused(false, webView)
        state.setPaused(false, webView)
        assertFalse(state.isPaused)
        assertEquals(
            listOf("onPause", "pauseTimers", "resumeTimers", "onResume"),
            webView.events,
        )
    }

    @Test
    fun replacementViewInheritsPausedStateOnlyWhenPaused() {
        val state = DashboardBrowser.PauseState()
        val activeReplacement = RecordingWebView()

        state.onViewReplaced(activeReplacement)
        assertEquals(emptyList<String>(), activeReplacement.events)

        state.setPaused(true, null)
        assertTrue(state.isPaused)

        val pausedReplacement = RecordingWebView()
        state.onViewReplaced(pausedReplacement)
        assertEquals(listOf("onPause", "pauseTimers"), pausedReplacement.events)

        state.setPaused(false, pausedReplacement)
        assertEquals(
            listOf("onPause", "pauseTimers", "resumeTimers", "onResume"),
            pausedReplacement.events,
        )
    }
}

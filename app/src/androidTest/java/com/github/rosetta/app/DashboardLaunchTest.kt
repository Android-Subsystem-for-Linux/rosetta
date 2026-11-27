package com.github.rosetta.app

import android.annotation.SuppressLint
import android.content.Intent
import android.os.SystemClock
import android.view.InputDevice
import android.view.MotionEvent
import android.view.View
import android.webkit.WebView
import android.widget.Button
import android.widget.TextView
import androidx.core.view.allViews
import androidx.core.view.isVisible
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.runner.lifecycle.ActivityLifecycleCallback
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import kotlin.coroutines.resume
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.json.JSONArray
import org.junit.Assert.assertNotSame
import org.junit.Assume.assumeTrue
import org.junit.Test

class DashboardLaunchTest {
    @Test
    @SuppressLint("RequiresFeature") // The test checks the feature before installing the script.
    fun failedFirstDocumentRetriesIntoTheInteractiveDashboard() = runBlocking {
        assumeTrue(WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT))
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val monitor = ActivityLifecycleMonitorRegistry.getInstance()
        lateinit var first: WebView
        val injectFailure = ActivityLifecycleCallback { activity, stage ->
            if (activity is MainActivity && stage == Stage.CREATED) {
                first = activity.window.decorView.allViews.filterIsInstance<WebView>().single()
                WebViewCompat.addDocumentStartJavaScript(
                    first,
                    """rosettaBridge.postMessage(JSON.stringify({method:"firstPage",params:{kind:"error",detail:"test-document"}}));""",
                    setOf(ArcaneBootstrap.ARCANE_ORIGIN),
                )
            }
        }
        monitor.addLifecycleCallback(injectFailure)
        val activity = try {
            val intent = Intent(
                instrumentation.targetContext,
                MainActivity::class.java,
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            instrumentation.startActivitySync(intent) as MainActivity
        } finally {
            monitor.removeLifecycleCallback(injectFailure)
        }
        try {
            awaitUi { activity.findViewById<Button>(R.id.launch_retry)?.isShown == true }
            withContext(Dispatchers.Main) {
                val details = activity.findViewById<TextView>(R.id.launch_details)
                check(details.isVisible && details.text.contains("test-document"))
                activity.findViewById<Button>(R.id.launch_retry).performClick()
            }
            awaitUi { activity.findViewById<View>(R.id.launch_cover) == null }
            val page = withContext(Dispatchers.Main) {
                activity.window.decorView.allViews.filterIsInstance<WebView>().single()
            }
            assertNotSame(first, page)
            tapFirstLink(page)
        } finally {
            withContext(Dispatchers.Main) { activity.finish() }
        }
    }

    private suspend fun tapFirstLink(page: WebView) {
        val script = """
            (() => {
                if (location.pathname !== '/containers') return null;
                const a = document.querySelector('main [data-slot="resource-card"] h3 a')
                    || document.querySelector('[data-testid="rosetta-status-bar"] a');
                const b = a.getBoundingClientRect();
                return [a.href, (b.left + b.width / 2) / innerWidth, (b.top + b.height / 2) / innerWidth];
            })()
        """.trimIndent()
        val (url, x, y) = withContext(Dispatchers.Main) {
            val values = JSONArray(
                suspendCancellableCoroutine<String> { reply ->
                    page.evaluateJavascript(script) { reply.resume(it) }
                },
            )
            val origin = IntArray(2)
            page.getLocationOnScreen(origin)
            Triple(
                values.getString(0),
                origin[0] + (values.getDouble(1) * page.width).toFloat(),
                origin[1] + (values.getDouble(2) * page.width).toFloat(),
            )
        }
        val down = SystemClock.uptimeMillis()
        for (action in listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP)) {
            val event = MotionEvent.obtain(down, SystemClock.uptimeMillis(), action, x, y, 0)
            event.source = InputDevice.SOURCE_TOUCHSCREEN
            InstrumentationRegistry.getInstrumentation().sendPointerSync(event)
            event.recycle()
        }
        awaitUi { page.url == url }
    }

    private suspend fun awaitUi(visible: () -> Boolean) = withTimeout(180.seconds) {
        while (!withContext(Dispatchers.Main) { visible() }) delay(50)
    }
}

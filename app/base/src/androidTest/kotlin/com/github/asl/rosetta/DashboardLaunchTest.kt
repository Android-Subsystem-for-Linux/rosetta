package com.github.asl.rosetta

import android.app.Instrumentation
import android.app.UiAutomation
import android.content.Intent
import android.graphics.Rect
import android.os.Build
import android.os.SystemClock
import android.view.InputDevice
import android.view.MotionEvent
import android.view.SurfaceView
import android.view.View
import android.view.accessibility.AccessibilityNodeInfo
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.core.view.allViews
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.dashboard.proto.OpenDisplayRequest
import com.github.asl.rosetta.dashboard.launch.DashboardLaunchScreen
import com.github.asl.rosetta.dashboard.launch.DashboardStatusCapsule
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotSame
import org.junit.Test

class DashboardLaunchTest {
    @Test
    fun displayReturnsToTheSameDashboard() = runBlocking {
        val activity = start(InstrumentationRegistry.getInstrumentation())
        try {
            assertEquals(
                "com.github.asl.rosetta.display.DisplayDashboardActivity",
                activity.javaClass.name,
            )
            awaitUi { (activity as MainStageHost).stage.isDashboardReady && page(activity) != null }
            val payloadBytes = OpenDisplayRequest.newBuilder()
                .setContainerId("missing")
                .setDark(true)
                .build()
                .toByteArray()
                .joinToString(",") { (it.toInt() and 0xFF).toString() }
            val dashboard = withContext(Dispatchers.Main) {
                checkNotNull(page(activity)).also {
                    val openMethod = "asl.dashboard.DashboardService/OpenDisplay"
                    it.evaluateJavascript(
                        """(function(){
                            var hub = window.__aslGrpcJsbHub;
                            var id = hub.nextStreamId();
                            hub.send({
                                streamId: id,
                                kind: {
                                    oneofKind: 'start',
                                    start: {method: '$openMethod', headers: []}
                                }
                            });
                            hub.send({
                                streamId: id,
                                kind: {
                                    oneofKind: 'message',
                                    message: new Uint8Array([$payloadBytes])
                                }
                            });
                            hub.send({
                                streamId: id,
                                kind: {oneofKind: 'halfClose', halfClose: true}
                            });
                        })()""",
                        null,
                    )
                }
            }
            awaitUi {
                !dashboard.isShown &&
                    activity.window.decorView.allViews.any {
                        it is SurfaceView && it.visibility == View.VISIBLE
                    } &&
                    activity.onBackPressedDispatcher.hasEnabledCallbacks()
            }
            withContext(Dispatchers.Main) { activity.onBackPressedDispatcher.onBackPressed() }
            awaitUi {
                page(activity) === dashboard &&
                    dashboard.isShown &&
                    activity.window.decorView.allViews.none {
                        it is SurfaceView && it.visibility == View.VISIBLE
                    }
            }
        } finally {
            withContext(NonCancellable) { finish(activity) }
        }
    }

    @Test
    fun killedPageRestoresWhereItWas() = runBlocking {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        // A connected UiAutomation enables accessibility, so WebView exposes the page's nodes.
        val automation = instrumentation.uiAutomation
        val activity = start(instrumentation)
        try {
            awaitAccessibility { findByTag(automation, DashboardLaunchScreen.TAG_OVERLAY) == null }
            val first = withContext(Dispatchers.Main) { page(activity) }
            killRenderer(first)
            awaitUi { page(activity).let { it != null && it !== first } }
            awaitAccessibility { findByTag(automation, DashboardLaunchScreen.TAG_OVERLAY) == null }
            // The restored page keeps its route, so the container card is still there to tap.
            tap(automation, "rosetta-ui")
            awaitUi { activity.onBackPressedDispatcher.hasEnabledCallbacks() }
            check(findByTag(automation, DashboardLaunchScreen.TAG_OVERLAY) == null)
        } finally {
            withContext(NonCancellable) { finish(activity) }
        }
    }

    @Test
    fun pageThatDiesWhileRestoringShowsTheErrorCard() = runBlocking {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val automation = instrumentation.uiAutomation
        val activity = start(instrumentation)
        try {
            awaitAccessibility { findByTag(automation, DashboardLaunchScreen.TAG_OVERLAY) == null }
            val first = withContext(Dispatchers.Main) { page(activity) }
            killRenderer(first)
            var restoring: WebView? = null
            awaitUi {
                restoring = page(activity)?.takeIf { it !== first }
                restoring != null
            }
            killRenderer(restoring)
            awaitAccessibility {
                findByTag(automation, DashboardStatusCapsule.TAG_RETRY_BUTTON) != null
            }
            val details = checkNotNull(
                findByTag(automation, DashboardStatusCapsule.TAG_FAILURE_DETAILS),
            )
            check(!details.text.isNullOrEmpty())
            val retry = checkNotNull(
                findByTag(automation, DashboardStatusCapsule.TAG_RETRY_BUTTON),
            )
            check(retry.performAction(AccessibilityNodeInfo.ACTION_CLICK))
            awaitAccessibility { findByTag(automation, DashboardLaunchScreen.TAG_OVERLAY) == null }
            withContext(Dispatchers.Main) {
                assertNotSame(restoring, page(activity))
                check(!activity.onBackPressedDispatcher.hasEnabledCallbacks())
            }
            tap(automation, "rosetta-ui")
            // The container page is a history entry above the list, so back now stays in the page.
            awaitUi { activity.onBackPressedDispatcher.hasEnabledCallbacks() }
        } finally {
            withContext(NonCancellable) { finish(activity) }
        }
    }

    private suspend fun finish(activity: ComponentActivity) =
        withContext(Dispatchers.Main) { activity.finish() }

    private fun start(instrumentation: Instrumentation): ComponentActivity =
        instrumentation.startActivitySync(
            Intent(instrumentation.targetContext, MainActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        ) as ComponentActivity

    /** The dashboard's active WebView; none between a reclaimed renderer and its restore. */
    private fun page(activity: ComponentActivity): WebView? =
        activity.window.decorView.allViews.filterIsInstance<WebView>().singleOrNull()

    /**
     * Ends the renderer without a crash, as the system does when it reclaims it. The isolated
     * renderer runs under another UID, so the test cannot signal it directly.
     */
    private suspend fun killRenderer(page: WebView?) =
        withContext(Dispatchers.Main) { checkNotNull(page).loadUrl("chrome://kill") }

    /** Touches the middle of the first page node labelled [label], as a finger would. */
    private suspend fun tap(automation: UiAutomation, label: String) {
        val bounds = Rect()
        withTimeout(60.seconds) {
            while (true) {
                val node = rootNode(automation)?.let { find(it, label) }
                if (node != null) {
                    node.getBoundsInScreen(bounds)
                    break
                }
                delay(200)
            }
        }
        val down = SystemClock.uptimeMillis()
        for (action in listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP)) {
            val event = MotionEvent.obtain(
                down,
                SystemClock.uptimeMillis(),
                action,
                bounds.exactCenterX(),
                bounds.exactCenterY(),
                0,
            )
            event.source = InputDevice.SOURCE_TOUCHSCREEN
            InstrumentationRegistry.getInstrumentation().sendPointerSync(event)
            event.recycle()
        }
    }

    /**
     * Queries the live accessibility tree off the main thread. Android's in-process
     * `AccessibilityCache` can retain stale Compose or WebView nodes across polling ticks, so
     * flush it on API 34+ before querying.
     */
    private fun rootNode(automation: UiAutomation): AccessibilityNodeInfo? {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            automation.clearCache()
        }
        return automation.rootInActiveWindow
    }

    private fun findByTag(automation: UiAutomation, tag: String): AccessibilityNodeInfo? =
        rootNode(automation)?.let { searchByTag(it, tag) }?.takeIf { it.refresh() }

    private fun searchByTag(node: AccessibilityNodeInfo, tag: String): AccessibilityNodeInfo? {
        if (node.viewIdResourceName == tag) return node
        for (i in 0 until node.childCount) {
            node.getChild(i)?.let { searchByTag(it, tag) }?.let { return it }
        }
        return null
    }

    private fun find(node: AccessibilityNodeInfo, label: String): AccessibilityNodeInfo? {
        if (node.text?.toString() == label || node.contentDescription?.toString() == label) {
            return node
        }
        for (i in 0 until node.childCount) {
            node.getChild(i)?.let { find(it, label) }?.let { return it }
        }
        return null
    }

    private suspend fun awaitAccessibility(condition: () -> Boolean) = withTimeout(180.seconds) {
        while (!condition()) delay(50)
    }

    private suspend fun awaitUi(visible: () -> Boolean) = withTimeout(180.seconds) {
        while (!withContext(Dispatchers.Main) { visible() }) delay(10)
    }
}

package com.github.asl.rosetta

import android.app.Instrumentation
import android.app.UiAutomation
import android.content.Intent
import android.os.Build
import android.view.SurfaceView
import android.view.View
import android.view.accessibility.AccessibilityNodeInfo
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.core.net.toUri
import androidx.core.view.allViews
import androidx.fragment.app.FragmentActivity
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.dashboard.proto.OpenDisplayRequest
import com.github.asl.rosetta.dashboard.launch.DashboardLaunchScreen
import com.github.asl.rosetta.dashboard.launch.DashboardStatusCapsule
import kotlin.time.Duration.Companion.milliseconds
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
                "com.github.asl.rosetta.graphics.DisplayShellActivity",
                activity.javaClass.name,
            )
            awaitUi {
                val main = (activity as FragmentActivity).supportFragmentManager
                    .findFragmentById(R.id.main_fragment_container) as? MainFragment
                main?.isDashboardReady == true && page(activity) != null
            }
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
                            var stream = window.__aslGrpcJsbChannel.openStream(
                                '$openMethod',
                                {},
                                null,
                                {onHeaders: function(){}, onMessage: function(){}, onClose: function(){}}
                            );
                            stream.send(new Uint8Array([$payloadBytes]));
                            stream.halfClose();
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
            val first = withContext(Dispatchers.Main) { checkNotNull(page(activity)) }
            navigateToRoute(first, "/images")
            awaitUi { activity.onBackPressedDispatcher.hasEnabledCallbacks() }
            // Wait past DashboardBrowser's 500ms saveState debounce so history is captured.
            delay(750.milliseconds)
            killRenderer(first)
            var restored: WebView? = null
            awaitUi {
                restored = page(activity)?.takeIf { it !== first }
                restored != null
            }
            awaitAccessibility { findByTag(automation, DashboardLaunchScreen.TAG_OVERLAY) == null }
            awaitUi {
                checkNotNull(restored).url?.toUri()?.path == "/images" &&
                    activity.onBackPressedDispatcher.hasEnabledCallbacks()
            }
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
            val recovered = withContext(Dispatchers.Main) {
                checkNotNull(page(activity)).also {
                    assertNotSame(restoring, it)
                    check(!activity.onBackPressedDispatcher.hasEnabledCallbacks())
                }
            }
            navigateToRoute(recovered, "/images")
            // The navigated route sits above the initial list, so back stays in the page.
            awaitUi { activity.onBackPressedDispatcher.hasEnabledCallbacks() }
        } finally {
            withContext(NonCancellable) { finish(activity) }
        }
    }

    private suspend fun finish(activity: ComponentActivity) =
        withContext(Dispatchers.Main) { activity.finish() }

    private fun start(instrumentation: Instrumentation): ComponentActivity =
        instrumentation.startActivitySync(
            Intent(instrumentation.targetContext, MainShellActivity::class.java)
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

    /** Navigates [page] to [path] on its current origin without hardcoding the backend port. */
    private suspend fun navigateToRoute(page: WebView, path: String) =
        withContext(Dispatchers.Main) {
            val current = checkNotNull(page.url).toUri()
            val target = current.buildUpon()
                .path(path)
                .clearQuery()
                .fragment(null)
                .build()
                .toString()
            page.loadUrl(target)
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

    private suspend fun awaitAccessibility(condition: () -> Boolean) = withTimeout(180.seconds) {
        while (!condition()) delay(50.milliseconds)
    }

    private suspend fun awaitUi(visible: () -> Boolean) = withTimeout(180.seconds) {
        while (!withContext(Dispatchers.Main) { visible() }) delay(10.milliseconds)
    }
}

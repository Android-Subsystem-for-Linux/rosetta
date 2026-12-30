package com.github.asl.rosetta.dashboard

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.util.Log
import android.webkit.CookieManager
import androidx.activity.ComponentActivity
import androidx.core.net.toUri
import java.net.URI
import java.util.Locale
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.coroutines.resume
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/**
 * Pure URL/cookie/font helpers plus main-thread Android shell actions (clipboard, external URLs)
 * and coroutine-safe single-flight session refresh coordination for [DashboardHost].
 */
internal object DashboardShellActions {
    private const val TAG = "DashboardHost"
    private const val CLIPBOARD_LABEL = "Rosetta"
    private const val LOOPBACK_SCHEME = "http"
    private const val LOOPBACK_HOST = "127.0.0.1"
    const val DEFAULT_FONT_SCALE = 1.0f
    private const val MIN_FONT_SCALE = 0.85f
    private const val MAX_FONT_SCALE = 1.30f

    /** Single-flight mutex coalescing concurrent session refresh calls without blocking threads. */
    class SessionRefreshCoordinator {
        private val mutex = Mutex()
        private val completedEpoch = AtomicLong(0L)

        suspend fun runSingleFlight(action: suspend () -> Boolean): Boolean {
            val callerEpoch = completedEpoch.get()
            return mutex.withLock {
                if (completedEpoch.get() != callerEpoch) return@withLock true
                val refreshed = action()
                if (refreshed) completedEpoch.incrementAndGet()
                refreshed
            }
        }
    }

    /** Extracts relative `path?query#hash` from a loopback dashboard URL for cross-port recovery. */
    fun extractRecoveryPath(url: String?): String? {
        val raw = url?.trim()?.takeIf { it.isNotEmpty() } ?: return null
        val parsed = runCatching { URI(raw) }.getOrNull() ?: return null
        if (parsed.scheme != LOOPBACK_SCHEME || parsed.host != LOOPBACK_HOST) return null
        val path = parsed.rawPath?.takeIf { it.startsWith("/") } ?: return null
        return buildString {
            append(path)
            parsed.rawQuery?.let { query ->
                append('?')
                append(query)
            }
            parsed.rawFragment?.let { fragment ->
                append('#')
                append(fragment)
            }
        }
    }

    /** Validates an external URL, permitting only `http` and `https` with a non-empty host. */
    fun parseAllowedExternalUrl(rawUrl: String): String? {
        val trimmed = rawUrl.trim()
        if (trimmed.isEmpty()) return null
        val schemeEnd = trimmed.indexOf("://")
        if (schemeEnd <= 0) return null
        val scheme = trimmed.substring(0, schemeEnd).lowercase(Locale.ROOT)
        if (scheme != "http" && scheme != "https") return null
        val afterScheme = trimmed.substring(schemeEnd + 3)
        val authorityEnd = afterScheme.indexOfAny(charArrayOf('/', '?', '#'))
        val authority = if (authorityEnd == -1) {
            afterScheme
        } else {
            afterScheme.substring(0, authorityEnd)
        }
        if (authority.isBlank() || authority.any(Char::isWhitespace)) return null
        val hostPort = authority.substringAfterLast('@')
        val host = if (hostPort.startsWith("[")) {
            hostPort.substringBefore(']').removePrefix("[")
        } else {
            hostPort.substringBefore(':')
        }
        if (host.isBlank()) return null
        return trimmed
    }

    fun readClipboard(context: Context): String {
        val manager = context.getSystemService(ClipboardManager::class.java) ?: return ""
        val clip = try {
            if (!manager.hasPrimaryClip()) return ""
            manager.primaryClip
        } catch (error: SecurityException) {
            Log.w(TAG, "Clipboard read denied", error)
            return ""
        }
        if (clip == null || clip.itemCount == 0) return ""
        return clip.getItemAt(0).text?.toString().orEmpty()
    }

    fun writeClipboard(context: Context, text: String) {
        val manager = context.getSystemService(ClipboardManager::class.java) ?: return
        manager.setPrimaryClip(ClipData.newPlainText(CLIPBOARD_LABEL, text))
    }

    fun openExternalUrl(activity: ComponentActivity, url: String) {
        val uri = url.toUri()
        try {
            activity.startActivity(Intent(Intent.ACTION_VIEW, uri))
        } catch (error: ActivityNotFoundException) {
            Log.w(TAG, "No application can open $uri", error)
        }
    }

    suspend fun syncResponseCookies(
        cookieManager: CookieManager,
        url: String,
        cookies: List<String>,
    ) {
        if (cookies.isEmpty()) return
        for (cookie in cookies) {
            val accepted: Boolean = suspendCancellableCoroutine { cont ->
                val resumed = AtomicBoolean(false)
                cookieManager.setCookie(url, cookie) { value ->
                    if (resumed.compareAndSet(false, true) && cont.isActive) {
                        cont.resume(value == true)
                    }
                }
            }
            if (!accepted) {
                Log.w(TAG, "CookieManager rejected dashboard cookie for $url")
            }
        }
        cookieManager.flush()
    }

    fun clampFontScale(scale: Float): Float = scale.coerceIn(MIN_FONT_SCALE, MAX_FONT_SCALE)

    fun isNightMode(context: Context): Boolean =
        (context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) ==
            Configuration.UI_MODE_NIGHT_YES
}

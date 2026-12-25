package com.github.asl.sys.graphics.client

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import java.nio.charset.StandardCharsets
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch

/**
 * Bidirectional loop-free clipboard synchronizer between Android's [ClipboardManager] and a guest
 * Wayland display session.
 */
internal class DisplayClipboardSync(
    private val context: Context,
    private val scope: CoroutineScope,
    private val pushToGuest: suspend (mimeType: String, data: ByteArray) -> Boolean,
) {
    private val manager: ClipboardManager? = context.getSystemService(ClipboardManager::class.java)
    private val lock = Any()
    private var lastSyncedText: String? = null
    private var started = false

    private val primaryClipListener = ClipboardManager.OnPrimaryClipChangedListener {
        pushAndroidClipboardToGuest()
    }

    fun start() {
        val cb = manager ?: return
        synchronized(lock) {
            if (started) return
            started = true
        }
        cb.addPrimaryClipChangedListener(primaryClipListener)
        pushAndroidClipboardToGuest()
    }

    fun stop() {
        val cb = manager ?: return
        synchronized(lock) {
            if (!started) return
            started = false
        }
        cb.removePrimaryClipChangedListener(primaryClipListener)
    }

    fun pushAndroidClipboardToGuest(force: Boolean = false) {
        scope.launch { syncAndroidClipboardToGuest(force) }
    }

    suspend fun syncAndroidClipboardToGuest(
        force: Boolean = false,
    ): DisplayClient.ClipboardSyncResult {
        val cb = manager ?: return DisplayClient.ClipboardSyncResult.EMPTY
        val clip = cb.primaryClip ?: return DisplayClient.ClipboardSyncResult.EMPTY
        if (clip.itemCount <= 0) return DisplayClient.ClipboardSyncResult.EMPTY
        val text = clip.getItemAt(0).coerceToText(context)?.toString()
            ?: return DisplayClient.ClipboardSyncResult.EMPTY
        if (text.isEmpty()) return DisplayClient.ClipboardSyncResult.EMPTY
        val bytes = text.toByteArray(StandardCharsets.UTF_8)
        if (bytes.size > MAX_CLIPBOARD_BYTES) {
            return DisplayClient.ClipboardSyncResult.TOO_LARGE
        }
        synchronized(lock) {
            if (!force && text == lastSyncedText) {
                return DisplayClient.ClipboardSyncResult.UNCHANGED
            }
        }
        if (!pushToGuest(MIME_UTF8, bytes)) {
            return DisplayClient.ClipboardSyncResult.FAILED
        }
        synchronized(lock) {
            lastSyncedText = text
        }
        return DisplayClient.ClipboardSyncResult.SYNCED
    }

    fun onGuestClipboardChanged(mimeType: String, data: ByteArray) {
        val cb = manager ?: return
        if (!mimeType.startsWith("text/") || data.isEmpty() || data.size > MAX_CLIPBOARD_BYTES) {
            return
        }
        val text = String(data, StandardCharsets.UTF_8)
        synchronized(lock) {
            if (text == lastSyncedText) return
            lastSyncedText = text
        }
        val label = context.applicationInfo.loadLabel(context.packageManager)
        cb.setPrimaryClip(ClipData.newPlainText(label, text))
    }

    private companion object {
        const val MIME_UTF8 = "text/plain;charset=utf-8"
        const val MAX_CLIPBOARD_BYTES = 128 * 1024
    }
}

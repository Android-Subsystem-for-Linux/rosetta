package com.github.asl.sys.display.client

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
class DisplayClipboardSync(
    private val context: Context,
    private val scope: CoroutineScope,
    private val pushToGuest: suspend (mimeType: String, data: ByteArray) -> Boolean,
) {
    enum class SyncResult { SYNCED, UNCHANGED, EMPTY, TOO_LARGE, FAILED }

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

    suspend fun syncAndroidClipboardToGuest(force: Boolean = false): SyncResult {
        val cb = manager ?: return SyncResult.EMPTY
        val clip = cb.primaryClip ?: return SyncResult.EMPTY
        if (clip.itemCount <= 0) return SyncResult.EMPTY
        val text = clip.getItemAt(0).coerceToText(context)?.toString() ?: return SyncResult.EMPTY
        if (text.isEmpty()) return SyncResult.EMPTY
        val bytes = text.toByteArray(StandardCharsets.UTF_8)
        if (bytes.size > MAX_CLIPBOARD_BYTES) {
            return SyncResult.TOO_LARGE
        }
        synchronized(lock) {
            if (!force && text == lastSyncedText) return SyncResult.UNCHANGED
        }
        if (!pushToGuest(MIME_UTF8, bytes)) {
            return SyncResult.FAILED
        }
        synchronized(lock) {
            lastSyncedText = text
        }
        return SyncResult.SYNCED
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

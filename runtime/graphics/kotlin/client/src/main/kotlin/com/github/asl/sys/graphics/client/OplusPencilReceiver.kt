package com.github.asl.sys.graphics.client

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import androidx.core.content.ContextCompat

/**
 * Listens for ColorOS / OxygenOS stylus barrel double-click broadcasts and forwards them to the
 * native input engine to toggle Pen and Eraser tools.
 */
internal class OplusPencilReceiver(private val onDoubleClick: () -> Unit) :
    BroadcastReceiver(),
    AutoCloseable {
    private var registeredContext: Context? = null

    fun register(context: Context) {
        if (registeredContext != null) return
        val filter = IntentFilter(ACTION_PENCIL_DOUBLE_CLICK)
        ContextCompat.registerReceiver(context, this, filter, ContextCompat.RECEIVER_EXPORTED)
        registeredContext = context
    }

    override fun onReceive(context: Context, intent: Intent?) {
        if (intent?.action == ACTION_PENCIL_DOUBLE_CLICK) {
            onDoubleClick()
        }
    }

    override fun close() {
        val context = registeredContext ?: return
        registeredContext = null
        runCatching { context.unregisterReceiver(this) }.onFailure {}
    }

    internal companion object {
        const val ACTION_PENCIL_DOUBLE_CLICK = "com.oplus.ipemanager.action.PENCIL_DOUBLE_CLICK"
    }
}

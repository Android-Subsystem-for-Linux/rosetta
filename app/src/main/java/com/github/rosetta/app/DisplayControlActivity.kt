package com.github.rosetta.app

import android.app.Activity
import android.content.Intent
import android.os.Bundle

/**
 * Shell/root-only trampoline (`android.permission.DUMP`) that forwards display attach/close
 * commands from `adb shell am start` into the single foreground [MainActivity] with a
 * process-private token so untrusted apps cannot control container display routing.
 */
class DisplayControlActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val forward = Intent(this, MainActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
            putExtra(MainActivity.EXTRA_DISPLAY_CONTROL_TOKEN, MainActivity.displayControlToken)
            if (intent.getBooleanExtra(MainActivity.EXTRA_CLOSE_DISPLAY, false)) {
                putExtra(MainActivity.EXTRA_CLOSE_DISPLAY, true)
            }
            intent.getStringExtra(MainActivity.EXTRA_DISPLAY_CONTAINER_ID)?.let {
                putExtra(MainActivity.EXTRA_DISPLAY_CONTAINER_ID, it)
            }
            intent.getStringExtra(MainActivity.EXTRA_DISPLAY_CONTAINER_NAME)?.let {
                putExtra(MainActivity.EXTRA_DISPLAY_CONTAINER_NAME, it)
            }
        }
        startActivity(forward)
        finish()
    }
}

package com.github.rosetta.workers

import android.app.Service
import android.content.Intent
import android.os.IBinder
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry

open class ComponentService :
    Service(),
    LifecycleOwner {
    override fun onBind(intent: Intent?): IBinder? = null

    final override val lifecycle: Lifecycle
        field = LifecycleRegistry(this)

    override fun onCreate() {
        super.onCreate()
        lifecycle.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
    }

    override fun onDestroy() {
        lifecycle.handleLifecycleEvent(Lifecycle.Event.ON_DESTROY)
        super.onDestroy()
    }
}

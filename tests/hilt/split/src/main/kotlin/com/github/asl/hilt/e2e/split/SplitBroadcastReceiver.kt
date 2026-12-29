package com.github.asl.hilt.e2e.split

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import com.github.asl.hilt.e2e.base.BaseSingletonRepo
import dagger.hilt.android.AndroidEntryPoint
import dagger.hilt.android.qualifiers.ApplicationContext
import javax.inject.Inject
import javax.inject.Named

@AndroidEntryPoint
open class SplitBroadcastReceiver : BroadcastReceiver() {
    @Inject
    lateinit var baseRepo: BaseSingletonRepo

    @Inject
    @Named("base_tag")
    lateinit var baseTag: String

    @Inject
    lateinit var splitSingleton: SplitSingletonState

    @Inject
    @ApplicationContext
    lateinit var appContext: Context

    var receivedCount: Int = 0
        private set

    override fun onReceive(context: Context, intent: Intent) {
        receivedCount += 1
    }
}

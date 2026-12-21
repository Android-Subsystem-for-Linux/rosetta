package com.github.asl.hilt.e2e.split

import android.app.Service
import android.content.Intent
import android.os.IBinder
import com.github.asl.hilt.e2e.base.BaseServiceTag
import com.github.asl.hilt.e2e.base.BaseSingletonRepo
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject

@AndroidEntryPoint
open class SplitService : Service() {
    @Inject
    lateinit var baseRepo: BaseSingletonRepo

    @Inject
    lateinit var baseServiceTag: BaseServiceTag

    @Inject
    lateinit var splitSingleton: SplitSingletonState

    @Inject
    lateinit var splitService: SplitServiceState

    @Inject
    lateinit var selfService: Service

    override fun onBind(intent: Intent?): IBinder? = null
}

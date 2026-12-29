package com.github.asl.hilt.e2e.split

import android.content.Context
import android.view.View
import com.github.asl.hilt.e2e.base.BaseActivityTag
import com.github.asl.hilt.e2e.base.BaseSingletonRepo
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject

@AndroidEntryPoint
open class SplitActivityView(context: Context) : View(context) {
    @Inject
    lateinit var baseRepo: BaseSingletonRepo

    @Inject
    lateinit var baseActivityTag: BaseActivityTag

    @Inject
    lateinit var splitSingleton: SplitSingletonState

    @Inject
    lateinit var splitActivity: SplitActivityState

    @Inject
    lateinit var splitView: SplitViewState

    @Inject
    lateinit var selfView: View
}

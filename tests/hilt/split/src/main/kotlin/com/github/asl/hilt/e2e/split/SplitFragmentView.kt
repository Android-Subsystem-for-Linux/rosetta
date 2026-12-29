package com.github.asl.hilt.e2e.split

import android.content.Context
import android.view.View
import com.github.asl.hilt.e2e.base.BaseFragmentTag
import com.github.asl.hilt.e2e.base.BaseSingletonRepo
import dagger.hilt.android.AndroidEntryPoint
import dagger.hilt.android.WithFragmentBindings
import javax.inject.Inject

@AndroidEntryPoint
@WithFragmentBindings
open class SplitFragmentView(context: Context) : View(context) {
    @Inject
    lateinit var baseRepo: BaseSingletonRepo

    @Inject
    lateinit var baseFragmentTag: BaseFragmentTag

    @Inject
    lateinit var splitSingleton: SplitSingletonState

    @Inject
    lateinit var splitActivity: SplitActivityState

    @Inject
    lateinit var splitFragment: SplitFragmentState

    @Inject
    lateinit var splitView: SplitViewState

    @Inject
    lateinit var selfView: View
}

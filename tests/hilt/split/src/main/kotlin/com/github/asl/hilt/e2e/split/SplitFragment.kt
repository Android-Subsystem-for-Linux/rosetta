package com.github.asl.hilt.e2e.split

import androidx.fragment.app.Fragment
import com.github.asl.hilt.e2e.base.BaseActivityTag
import com.github.asl.hilt.e2e.base.BaseFragmentTag
import com.github.asl.hilt.e2e.base.BaseSingletonRepo
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject

@AndroidEntryPoint
open class SplitFragment : Fragment() {
    @Inject
    lateinit var baseRepo: BaseSingletonRepo

    @Inject
    lateinit var baseActivityTag: BaseActivityTag

    @Inject
    lateinit var baseFragmentTag: BaseFragmentTag

    @Inject
    lateinit var splitSingleton: SplitSingletonState

    @Inject
    lateinit var splitRetained: SplitRetainedState

    @Inject
    lateinit var splitActivity: SplitActivityState

    @Inject
    lateinit var splitFragment: SplitFragmentState

    @Inject
    lateinit var selfFragment: Fragment
}

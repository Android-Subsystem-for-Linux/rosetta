package com.github.asl.hilt.e2e.split

import android.content.Context
import androidx.fragment.app.FragmentActivity
import com.github.asl.hilt.e2e.base.BaseActivityTag
import com.github.asl.hilt.e2e.base.BaseRetainedRepo
import com.github.asl.hilt.e2e.base.BaseSingletonRepo
import dagger.hilt.android.AndroidEntryPoint
import dagger.hilt.android.qualifiers.ActivityContext
import dagger.hilt.android.qualifiers.ApplicationContext
import javax.inject.Inject
import javax.inject.Named

@AndroidEntryPoint
open class SplitActivity : FragmentActivity() {
    @Inject
    lateinit var baseRepo: BaseSingletonRepo

    @Inject
    @Named("base_tag")
    lateinit var baseTag: String

    @Inject
    lateinit var baseTable: Map<String, @JvmSuppressWildcards List<String>>

    @Inject
    lateinit var baseRetained: BaseRetainedRepo

    @Inject
    lateinit var baseActivityTag: BaseActivityTag

    @Inject
    @Named("split_tag")
    lateinit var splitTag: String

    @Inject
    lateinit var splitSingleton: SplitSingletonState

    @Inject
    lateinit var splitRetained: SplitRetainedState

    @Inject
    lateinit var splitActivity: SplitActivityState

    @Inject
    @ApplicationContext
    lateinit var appContext: Context

    @Inject
    @ActivityContext
    lateinit var activityContext: Context

    @Inject
    lateinit var fragmentActivity: FragmentActivity
}

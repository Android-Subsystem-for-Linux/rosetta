package com.github.asl.hilt.e2e.base

import androidx.fragment.app.FragmentActivity
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject

@AndroidEntryPoint
open class BaseHostActivity : FragmentActivity() {
    @Inject
    lateinit var baseRepo: BaseSingletonRepo
}

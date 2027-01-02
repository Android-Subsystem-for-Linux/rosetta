package com.github.asl.hilt.e2e.base

import com.github.asl.hilt.SplitBridge
import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.android.components.FragmentComponent

@SplitBridge
@EntryPoint
@InstallIn(FragmentComponent::class)
interface BaseFragmentBridge {
    fun baseFragmentTag(): BaseFragmentTag
}

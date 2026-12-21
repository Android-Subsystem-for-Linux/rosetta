package com.github.asl.hilt.e2e.split

import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.ViewModel
import com.github.asl.hilt.e2e.base.BaseRetainedRepo
import com.github.asl.hilt.e2e.base.BaseSingletonRepo
import dagger.hilt.android.lifecycle.HiltViewModel
import javax.inject.Inject

@HiltViewModel
class SplitStandardViewModel @Inject constructor(
    val baseRepo: BaseSingletonRepo,
    val baseRetained: BaseRetainedRepo,
    val splitSingleton: SplitSingletonState,
    val splitRetained: SplitRetainedState,
    val vmScoped: SplitVmScopedState,
    val vmScopedAlias: SplitVmScopedState,
    val savedStateHandle: SavedStateHandle,
) : ViewModel()

package com.github.asl.hilt.e2e.split

import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.ViewModel
import com.github.asl.hilt.e2e.base.BaseSingletonRepo
import dagger.assisted.Assisted
import dagger.assisted.AssistedFactory
import dagger.assisted.AssistedInject
import dagger.hilt.android.lifecycle.HiltViewModel

@HiltViewModel(assistedFactory = SplitAssistedViewModel.Factory::class)
class SplitAssistedViewModel @AssistedInject constructor(
    val baseRepo: BaseSingletonRepo,
    val splitRetained: SplitRetainedState,
    val vmScoped: SplitVmScopedState,
    val savedStateHandle: SavedStateHandle,
    @Assisted val itemId: String,
) : ViewModel() {
    @AssistedFactory
    interface Factory {
        fun create(itemId: String): SplitAssistedViewModel
    }
}

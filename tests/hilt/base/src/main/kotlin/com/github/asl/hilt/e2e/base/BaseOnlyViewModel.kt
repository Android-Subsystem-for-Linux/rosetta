package com.github.asl.hilt.e2e.base

import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.ViewModel
import dagger.hilt.android.lifecycle.HiltViewModel
import javax.inject.Inject

@HiltViewModel
class BaseOnlyViewModel @Inject constructor(
    val baseRepo: BaseSingletonRepo,
    val savedStateHandle: SavedStateHandle,
) : ViewModel()

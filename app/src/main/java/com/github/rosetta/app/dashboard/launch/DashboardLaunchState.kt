package com.github.rosetta.app.dashboard.launch

import androidx.annotation.StringRes
import com.github.rosetta.app.R
import javax.inject.Inject
import javax.inject.Singleton
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** Observable launch progress updated by startup tasks and rendered by [DashboardLaunchScreen]. */
@Singleton
class DashboardLaunchState @Inject constructor() {
    private val _stageLabel = MutableStateFlow(R.string.status_starting_engine)
    val stageLabel: StateFlow<Int> = _stageLabel.asStateFlow()

    private val _importProgress = MutableStateFlow<Float?>(null)
    val importProgress: StateFlow<Float?> = _importProgress.asStateFlow()

    fun stage(@StringRes label: Int) {
        _stageLabel.value = label
        _importProgress.value = null
    }

    fun progress(fraction: Float) {
        _importProgress.value = fraction
    }
}

package com.github.rosetta.app

import android.os.Parcelable
import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.github.rosetta.app.dashboard.launch.DashboardLaunchState
import com.github.rosetta.app.preferences.AppPreferences
import com.github.rosetta.app.preferences.DisplayPreferences
import dagger.hilt.android.lifecycle.HiltViewModel
import javax.inject.Inject
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.parcelize.Parcelize

@HiltViewModel
class MainViewModel @Inject constructor(
    state: SavedStateHandle,
    val launchState: DashboardLaunchState,
    val displayPreferences: DisplayPreferences,
    private val appPreferences: AppPreferences,
) : ViewModel() {
    @Parcelize
    data class DisplayTarget(
        val containerId: String,
        val name: String,
        val dark: Boolean,
        val oled: Boolean,
    ) : Parcelable

    private val destination = state.getMutableStateFlow<DisplayTarget?>("display", null)
    val display = destination.asStateFlow()

    fun openDisplay(containerId: String, name: String, dark: Boolean, oled: Boolean) {
        destination.value =
            DisplayTarget(containerId, name.ifBlank { containerId.take(12) }, dark, oled)
    }

    fun closeDisplay() {
        destination.value = null
    }

    suspend fun shouldOfferNotifications(): Boolean = !appPreferences.isNotificationPromptShown()

    fun notificationPromptShown() {
        viewModelScope.launch { appPreferences.markNotificationPromptShown() }
    }
}

package com.github.asl.rosetta

import android.os.Parcelable
import androidx.activity.ComponentActivity
import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.withResumed
import com.github.asl.foundation.RuntimePermission
import com.github.asl.foundation.RuntimePermissionRegistry
import com.github.asl.rosetta.dashboard.PermissionStateTracker
import com.github.asl.rosetta.dashboard.launch.DashboardLaunchState
import com.github.asl.rosetta.preferences.AppPreferences
import com.github.asl.rosetta.preferences.DisplayPreferences
import dagger.hilt.android.lifecycle.HiltViewModel
import javax.inject.Inject
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.parcelize.Parcelize

@HiltViewModel
class MainViewModel @Inject constructor(
    state: SavedStateHandle,
    val launchState: DashboardLaunchState,
    val displayPreferences: DisplayPreferences,
    private val appPreferences: AppPreferences,
    private val permissionRegistry: RuntimePermissionRegistry,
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

    private val permissionTracker = PermissionStateTracker()
    private val permissionMutex = Mutex()
    private val _permissionItems = MutableStateFlow<List<PermissionStateTracker.Item>>(emptyList())
    internal val permissionItems: StateFlow<List<PermissionStateTracker.Item>> =
        _permissionItems.asStateFlow()

    private val _permissionsDialogVisible = MutableStateFlow(false)
    val permissionsDialogVisible: StateFlow<Boolean> = _permissionsDialogVisible.asStateFlow()

    @Volatile
    private var autoOfferEvaluated = false

    val hasEvaluatedAutoOffer: Boolean get() = autoOfferEvaluated

    fun openDisplay(containerId: String, name: String, dark: Boolean, oled: Boolean) {
        destination.value =
            DisplayTarget(containerId, name.ifBlank { containerId.take(12) }, dark, oled)
    }

    fun closeDisplay() {
        destination.value = null
    }

    fun openPermissionsDialog() {
        _permissionsDialogVisible.value = true
    }

    fun dismissPermissionsDialog() {
        _permissionsDialogVisible.value = false
        val ids = _permissionItems.value.map { it.id }
        viewModelScope.launch { appPreferences.acknowledgePermissions(ids) }
    }

    suspend fun refreshPermissions(activity: ComponentActivity) {
        val newlyGranted = permissionMutex.withLock {
            refreshPermissionsLocked(activity)
        }
        notifyNewlyGranted(activity, newlyGranted)
    }

    suspend fun onPermissionRequestResult(
        activity: ComponentActivity,
        results: Map<String, Boolean>,
    ) {
        val newlyGranted = permissionMutex.withLock {
            val granted = results.filterValues { it }.keys
            val denied = results.filterValues { !it }.keys
            appPreferences.recordPermissionOutcomes(granted, denied)
            refreshPermissionsLocked(activity)
        }
        notifyNewlyGranted(activity, newlyGranted)
    }

    suspend fun evaluateAutoOpenPermissions(activity: ComponentActivity) {
        val newlyGranted = permissionMutex.withLock {
            if (autoOfferEvaluated) return
            val newlyGranted = refreshPermissionsLocked(activity)
            if (!_permissionsDialogVisible.value) {
                val acknowledged = appPreferences.acknowledgedPermissionIds()
                if (permissionTracker.shouldAutoOpen(_permissionItems.value, acknowledged)) {
                    _permissionsDialogVisible.value = true
                }
            }
            autoOfferEvaluated = true
            newlyGranted
        }
        notifyNewlyGranted(activity, newlyGranted)
    }

    private suspend fun refreshPermissionsLocked(
        activity: ComponentActivity,
    ): List<RuntimePermission> {
        val entries = permissionRegistry.inspect(activity)
        val denied = appPreferences.deniedAndroidPermissions()
        val result = permissionTracker.refresh(
            entries = entries,
            deniedPermissions = denied,
            shouldShowRationale = activity::shouldShowRequestPermissionRationale,
        )
        appPreferences.pruneGrantedPermissions(result.grantedPermissions)
        _permissionItems.value = result.items
        return result.newlyGrantedCapabilities
    }

    private suspend fun notifyNewlyGranted(
        activity: ComponentActivity,
        permissions: List<RuntimePermission>,
    ) {
        for (permission in permissions) {
            activity.lifecycle.withResumed {}
            permission.onGranted(activity)
        }
    }
}

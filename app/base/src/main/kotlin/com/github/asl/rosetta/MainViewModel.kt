package com.github.asl.rosetta

import android.content.Context
import android.os.Parcelable
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.withResumed
import com.github.asl.foundation.os.RuntimePermission
import com.github.asl.foundation.os.RuntimePermissionRegistry
import com.github.asl.rosetta.dashboard.PermissionStateTracker
import com.github.asl.rosetta.dashboard.launch.DashboardLaunchState
import com.github.asl.rosetta.preferences.AppPreferences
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

    suspend fun refreshPermissions(
        context: Context,
        lifecycle: Lifecycle,
        shouldShowRationale: (String) -> Boolean,
    ) {
        val newlyGranted = permissionMutex.withLock {
            refreshPermissionsLocked(context, shouldShowRationale)
        }
        notifyNewlyGranted(context, lifecycle, newlyGranted)
    }

    suspend fun onPermissionRequestResult(
        context: Context,
        lifecycle: Lifecycle,
        shouldShowRationale: (String) -> Boolean,
        results: Map<String, Boolean>,
    ) {
        val newlyGranted = permissionMutex.withLock {
            val granted = results.filterValues { it }.keys
            val denied = results.filterValues { !it }.keys
            appPreferences.recordPermissionOutcomes(granted, denied)
            refreshPermissionsLocked(context, shouldShowRationale)
        }
        notifyNewlyGranted(context, lifecycle, newlyGranted)
    }

    suspend fun evaluateAutoOpenPermissions(
        context: Context,
        lifecycle: Lifecycle,
        shouldShowRationale: (String) -> Boolean,
    ) {
        val newlyGranted = permissionMutex.withLock {
            if (autoOfferEvaluated) return
            val newlyGranted = refreshPermissionsLocked(context, shouldShowRationale)
            if (!_permissionsDialogVisible.value) {
                val acknowledged = appPreferences.acknowledgedPermissionIds()
                if (permissionTracker.shouldAutoOpen(_permissionItems.value, acknowledged)) {
                    _permissionsDialogVisible.value = true
                }
            }
            autoOfferEvaluated = true
            newlyGranted
        }
        notifyNewlyGranted(context, lifecycle, newlyGranted)
    }

    private suspend fun refreshPermissionsLocked(
        context: Context,
        shouldShowRationale: (String) -> Boolean,
    ): List<RuntimePermission> {
        val entries = permissionRegistry.inspect(context)
        val denied = appPreferences.deniedAndroidPermissions()
        val result = permissionTracker.refresh(
            entries = entries,
            deniedPermissions = denied,
            shouldShowRationale = shouldShowRationale,
        )
        appPreferences.pruneGrantedPermissions(result.grantedPermissions)
        _permissionItems.value = result.items
        return result.newlyGrantedCapabilities
    }

    private suspend fun notifyNewlyGranted(
        context: Context,
        lifecycle: Lifecycle,
        permissions: List<RuntimePermission>,
    ) {
        for (permission in permissions) {
            lifecycle.withResumed {}
            permission.onGranted(context)
        }
    }
}

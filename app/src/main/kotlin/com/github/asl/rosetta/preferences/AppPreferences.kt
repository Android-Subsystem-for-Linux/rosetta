package com.github.asl.rosetta.preferences

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringSetPreferencesKey
import javax.inject.Inject
import javax.inject.Singleton
import kotlinx.coroutines.flow.first

/** App-wide UI preferences persisted via Jetpack DataStore. */
@Singleton
class AppPreferences @Inject constructor(private val dataStore: DataStore<Preferences>) {
    suspend fun acknowledgedPermissionIds(): Set<String> =
        dataStore.data.first()[KEY_ACKNOWLEDGED_PERMISSION_IDS].orEmpty()

    suspend fun acknowledgePermissions(ids: Collection<String>) {
        if (ids.isEmpty()) return
        dataStore.edit { prefs ->
            prefs[KEY_ACKNOWLEDGED_PERMISSION_IDS] =
                prefs[KEY_ACKNOWLEDGED_PERMISSION_IDS].orEmpty() + ids
        }
    }

    suspend fun deniedAndroidPermissions(): Set<String> =
        dataStore.data.first()[KEY_DENIED_ANDROID_PERMISSIONS].orEmpty()

    suspend fun recordPermissionOutcomes(granted: Collection<String>, denied: Collection<String>) {
        if (granted.isEmpty() && denied.isEmpty()) return
        dataStore.edit { prefs ->
            val current = prefs[KEY_DENIED_ANDROID_PERMISSIONS].orEmpty()
            val updated = (current - granted.toSet()) + denied
            if (updated != current) {
                prefs[KEY_DENIED_ANDROID_PERMISSIONS] = updated
            }
        }
    }

    suspend fun pruneGrantedPermissions(granted: Collection<String>) {
        if (granted.isEmpty()) return
        dataStore.edit { prefs ->
            val current = prefs[KEY_DENIED_ANDROID_PERMISSIONS].orEmpty()
            val updated = current - granted.toSet()
            if (updated != current) {
                prefs[KEY_DENIED_ANDROID_PERMISSIONS] = updated
            }
        }
    }

    private companion object {
        val KEY_ACKNOWLEDGED_PERMISSION_IDS =
            stringSetPreferencesKey("acknowledged_permission_ids")
        val KEY_DENIED_ANDROID_PERMISSIONS =
            stringSetPreferencesKey("denied_android_permissions")
    }
}

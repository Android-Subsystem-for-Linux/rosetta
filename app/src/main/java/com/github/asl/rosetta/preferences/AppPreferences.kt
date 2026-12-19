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
    suspend fun promptedPermissionIds(): Set<String> =
        dataStore.data.first()[KEY_PROMPTED_PERMISSION_IDS].orEmpty()

    suspend fun markPermissionsPrompted(ids: Collection<String>) {
        if (ids.isEmpty()) return
        dataStore.edit { prefs ->
            prefs[KEY_PROMPTED_PERMISSION_IDS] =
                prefs[KEY_PROMPTED_PERMISSION_IDS].orEmpty() + ids
        }
    }

    private companion object {
        val KEY_PROMPTED_PERMISSION_IDS = stringSetPreferencesKey("prompted_permission_ids")
    }
}

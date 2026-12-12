package com.github.rosetta.app.preferences

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.edit
import javax.inject.Inject
import javax.inject.Singleton
import kotlinx.coroutines.flow.first

/** App-wide UI preferences persisted via Jetpack DataStore. */
@Singleton
class AppPreferences @Inject constructor(private val dataStore: DataStore<Preferences>) {
    suspend fun isNotificationPromptShown(): Boolean =
        dataStore.data.first()[KEY_NOTIFICATION_PROMPT_SHOWN] == true

    suspend fun markNotificationPromptShown() {
        dataStore.edit { it[KEY_NOTIFICATION_PROMPT_SHOWN] = true }
    }

    private companion object {
        val KEY_NOTIFICATION_PROMPT_SHOWN = booleanPreferencesKey("notification_prompt_shown")
    }
}

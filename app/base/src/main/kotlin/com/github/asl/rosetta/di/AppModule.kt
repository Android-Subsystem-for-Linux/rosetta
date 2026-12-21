package com.github.asl.rosetta.di

import android.content.Context
import androidx.datastore.core.DataStore
import androidx.datastore.core.handlers.ReplaceFileCorruptionHandler
import androidx.datastore.preferences.core.PreferenceDataStoreFactory
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.emptyPreferences
import androidx.datastore.preferences.preferencesDataStoreFile
import com.github.asl.foundation.os.RuntimePermissionRegistry
import com.github.asl.startup.StartupListener
import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.android.qualifiers.ApplicationContext
import dagger.hilt.components.SingletonComponent
import dagger.multibindings.IntoSet
import java.net.Proxy
import javax.inject.Singleton
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import okhttp3.OkHttpClient

@Module
@InstallIn(SingletonComponent::class)
object AppModule {
    private const val PREFS_DATASTORE_NAME = "rosetta_prefs"

    @Provides
    @Singleton
    @ProcessScope
    fun provideProcessScope(): CoroutineScope =
        CoroutineScope(SupervisorJob() + Dispatchers.Default)

    @Provides
    @Singleton
    fun providePreferencesDataStore(
        @ApplicationContext context: Context,
        @ProcessScope processScope: CoroutineScope,
    ): DataStore<Preferences> = PreferenceDataStoreFactory.create(
        corruptionHandler = ReplaceFileCorruptionHandler { emptyPreferences() },
        scope = CoroutineScope(processScope.coroutineContext + Dispatchers.IO),
        produceFile = { context.preferencesDataStoreFile(PREFS_DATASTORE_NAME) },
    )

    @Provides
    @Singleton
    fun provideDirectHttpClient(): OkHttpClient = OkHttpClient.Builder()
        .proxy(Proxy.NO_PROXY)
        .build()

    @Provides
    @Singleton
    fun provideRuntimePermissionRegistry(
        @ApplicationContext context: Context,
    ): RuntimePermissionRegistry = RuntimePermissionRegistry.discover(context)

    @Provides
    @IntoSet
    fun provideStartupLoggingListener(@ApplicationContext context: Context): StartupListener =
        StartupLoggingListener(context)
}

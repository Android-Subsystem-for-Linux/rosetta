package com.github.rosetta.startup.hilt

import android.app.Application
import com.github.rosetta.startup.StartupEngine
import com.github.rosetta.startup.StartupListener
import com.github.rosetta.startup.process.ProcessResolver
import com.github.rosetta.startup.task.TaskRegistration
import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.components.SingletonComponent
import dagger.multibindings.Multibinds
import javax.inject.Singleton

/**
 * Hilt module aggregating all KSP-generated [TaskRegistration]s and [StartupListener]s into a
 * process-wide singleton [StartupEngine].
 */
@Module
@InstallIn(SingletonComponent::class)
abstract class StartupHiltModule {
    @Multibinds
    abstract fun bindTaskRegistrations(): Map<String, TaskRegistration>

    @Multibinds
    abstract fun bindStartupListeners(): Set<StartupListener>

    companion object {
        @Provides
        @Singleton
        fun provideStartupEngine(
            application: Application,
            registrations: Map<String, @JvmSuppressWildcards TaskRegistration>,
            listeners: Set<@JvmSuppressWildcards StartupListener>,
        ): StartupEngine = StartupEngine(
            registrations = registrations,
            currentProcess = ProcessResolver.currentProcessName(application),
            packageName = application.packageName,
            listeners = listeners,
        )
    }
}

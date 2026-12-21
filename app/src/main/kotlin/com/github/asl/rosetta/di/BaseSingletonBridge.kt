package com.github.asl.rosetta.di

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import com.github.asl.process.BossClient
import com.github.asl.rosetta.dashboard.DashboardHost
import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.components.SingletonComponent
import kotlinx.coroutines.CoroutineScope

/** Singleton bindings exposed by `base` to feature Split Hilt bridges. */
@EntryPoint
@InstallIn(SingletonComponent::class)
interface BaseSingletonBridge {
    fun dashboardHost(): DashboardHost

    fun dataStore(): DataStore<Preferences>

    @ProcessScope
    fun processScope(): CoroutineScope

    fun bossClient(): BossClient
}

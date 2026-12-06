package com.github.rosetta.worker.di

import com.github.rosetta.worker.RoleFactoryRegistry
import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.components.SingletonComponent

/** Entry point used by [com.github.rosetta.worker.WorkerService] (base of 512 KSP subclasses). */
@EntryPoint
@InstallIn(SingletonComponent::class)
interface WorkerEntryPoint {
    fun roleFactoryRegistry(): RoleFactoryRegistry
}

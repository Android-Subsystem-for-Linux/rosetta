package com.github.rosetta.worker.di

import android.content.Context
import com.github.rosetta.worker.RoleFactoryRegistry
import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.android.qualifiers.ApplicationContext
import dagger.hilt.components.SingletonComponent
import javax.inject.Singleton

@Module
@InstallIn(SingletonComponent::class)
object WorkerModule {
    @Provides
    @Singleton
    fun provideRoleFactoryRegistry(@ApplicationContext context: Context): RoleFactoryRegistry =
        RoleFactoryRegistry.discover(context)
}

package com.github.asl.process

import android.content.Context
import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.android.qualifiers.ApplicationContext
import dagger.hilt.components.SingletonComponent
import javax.inject.Singleton

/** Process-wide Hilt bindings for Employee discovery, slot handoff, and single-birth state. */
@Module
@InstallIn(SingletonComponent::class)
object ProcessHiltModule {
    @Provides
    @Singleton
    fun provideEmployeeFactoryRegistry(): EmployeeFactoryRegistry =
        EmployeeFactoryRegistry.discover()

    @Provides
    @Singleton
    fun provideEmployeeSlotHandoff(@ApplicationContext context: Context): EmployeeSlotHandoff =
        EmployeeSlotHandoff.forContext(context)

    @Provides
    @Singleton
    fun provideEmployeeBirthStore(): EmployeeBirthStore = EmployeeBirthStore()

    @Provides
    fun provideEmployeeBirth(store: EmployeeBirthStore): EmployeeBirth = store.require()
}

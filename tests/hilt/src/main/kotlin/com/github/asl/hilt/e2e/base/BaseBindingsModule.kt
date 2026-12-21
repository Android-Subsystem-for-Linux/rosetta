package com.github.asl.hilt.e2e.base

import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.components.SingletonComponent
import javax.inject.Named
import javax.inject.Singleton

@Module
@InstallIn(SingletonComponent::class)
object BaseBindingsModule {
    @Provides
    @Singleton
    @Named("base_tag")
    fun provideBaseTag(): String = "from-base-singleton"

    @Provides
    @Singleton
    fun provideBaseTable(): Map<String, List<String>> = mapOf("tier" to listOf("base", "v1"))
}

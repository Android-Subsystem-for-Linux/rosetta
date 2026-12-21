package com.github.asl.hilt.e2e.split

import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.components.SingletonComponent
import javax.inject.Named
import javax.inject.Singleton

@Module
@InstallIn(SingletonComponent::class)
internal object SplitBindingsModule {
    @Provides
    @Singleton
    @Named("split_tag")
    fun provideSplitTag(): String = "from-split-internal-module"
}

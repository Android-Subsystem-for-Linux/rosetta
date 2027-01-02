package com.github.asl.hilt.e2e.base

import com.github.asl.hilt.SplitBridge
import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.components.SingletonComponent
import javax.inject.Named

@SplitBridge
@EntryPoint
@InstallIn(SingletonComponent::class)
interface BaseSingletonBridge {
    fun baseSingletonRepo(): BaseSingletonRepo

    @Named("base_tag")
    fun baseTag(): String

    fun baseTable(): Map<String, List<String>>
}

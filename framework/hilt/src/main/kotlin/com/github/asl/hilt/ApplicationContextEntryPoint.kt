package com.github.asl.hilt

import android.app.Application
import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.components.SingletonComponent

/** Exposes the host [Application] from base's [SingletonComponent] without reflection. */
@EntryPoint
@InstallIn(SingletonComponent::class)
interface ApplicationContextEntryPoint {
    fun application(): Application
}

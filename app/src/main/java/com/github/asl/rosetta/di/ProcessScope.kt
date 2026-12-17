package com.github.asl.rosetta.di

import javax.inject.Qualifier

/** Qualifier for the process-lifetime structured [kotlinx.coroutines.CoroutineScope]. */
@Qualifier
@Retention(AnnotationRetention.BINARY)
annotation class ProcessScope

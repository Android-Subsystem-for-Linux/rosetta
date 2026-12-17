package com.github.asl.startup.hilt

import javax.inject.Qualifier

/** Qualifier binding a generated [com.github.asl.startup.task.TaskCompute] to its `@Task` name. */
@Qualifier
@Retention(AnnotationRetention.RUNTIME)
annotation class TaskName(val value: String)

package com.github.rosetta.startup.hilt

import javax.inject.Qualifier

/** Qualifier binding a generated [com.github.rosetta.startup.task.TaskCompute] to its `@Task` name. */
@Qualifier
@Retention(AnnotationRetention.RUNTIME)
annotation class TaskName(val value: String)

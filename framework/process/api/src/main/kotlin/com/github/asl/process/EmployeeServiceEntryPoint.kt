package com.github.asl.process

import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.components.SingletonComponent

/**
 * Hilt entry point supplying process-scoped birth metadata and the factory registry to
 * [EmployeeService].
 */
@EntryPoint
@InstallIn(SingletonComponent::class)
interface EmployeeServiceEntryPoint {
    fun employeeBirth(): EmployeeBirth

    fun employeeFactories(): EmployeeFactoryRegistry
}

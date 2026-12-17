package com.github.asl.process.di

import com.github.asl.process.TradeFactoryRegistry
import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.components.SingletonComponent

/** Entry point used by [com.github.asl.process.EmployeeService] (base of 512 KSP subclasses). */
@EntryPoint
@InstallIn(SingletonComponent::class)
interface EmployeeEntryPoint {
    fun tradeFactoryRegistry(): TradeFactoryRegistry
}

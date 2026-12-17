package com.github.asl.process.di

import android.content.Context
import com.github.asl.process.TradeFactoryRegistry
import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.android.qualifiers.ApplicationContext
import dagger.hilt.components.SingletonComponent
import javax.inject.Singleton

@Module
@InstallIn(SingletonComponent::class)
object ProcessModule {
    @Provides
    @Singleton
    fun provideTradeFactoryRegistry(@ApplicationContext context: Context): TradeFactoryRegistry =
        TradeFactoryRegistry.discover(context)
}

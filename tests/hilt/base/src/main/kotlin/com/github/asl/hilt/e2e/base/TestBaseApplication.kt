package com.github.asl.hilt.e2e.base

import android.app.Application
import android.content.Context
import dagger.hilt.android.HiltAndroidApp

@HiltAndroidApp
open class TestBaseApplication : Application() {
    override fun getApplicationContext(): Context = this
}

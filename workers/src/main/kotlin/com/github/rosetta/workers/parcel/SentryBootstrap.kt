package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class SentryBootstrap(val cacheRoot: String, val dbFile: String) : Parcelable

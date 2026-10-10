package com.github.rosetta.workers.parcel

import android.os.Parcelable
import com.github.rosetta.proto.hosted.ExecutorBootstrap as BootstrapConfiguration
import kotlinx.parcelize.Parcelize

@Parcelize
data class ExecutorBootstrap(val configuration: BootstrapConfiguration) : Parcelable

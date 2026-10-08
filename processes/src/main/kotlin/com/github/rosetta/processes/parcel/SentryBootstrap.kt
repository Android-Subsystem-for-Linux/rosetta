package com.github.rosetta.processes.parcel
import android.os.Parcelable
import kotlinx.parcelize.Parcelize
/** Runtime resources only; process identity and OCI config come from startup. */
@Parcelize
data class SentryBootstrap(val cacheRoot: String, val dbFile: String, val memoryBackend: Int) :
    Parcelable

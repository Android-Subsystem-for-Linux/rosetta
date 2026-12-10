package com.github.rosetta.worker.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
class ParcelBytes(val value: ByteArray) : Parcelable

package com.github.asl.parcel.process

import android.os.Parcelable
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/** Generic empty trade argument shared by parameterless persistent trades. */
@Parcelize
@Serializable
data object EmptyArgument : Parcelable

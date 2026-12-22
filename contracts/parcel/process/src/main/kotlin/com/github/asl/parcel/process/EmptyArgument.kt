package com.github.asl.parcel.process

import android.os.Parcelable
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/** Generic empty role argument shared by parameterless persistent roles. */
@Parcelize
@Serializable
data object EmptyArgument : Parcelable

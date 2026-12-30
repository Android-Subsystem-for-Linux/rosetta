package com.github.asl.parcel.process

import android.os.Parcelable
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/** Generic empty argument shared by parameterless persistent Employees. */
@Parcelize
@Serializable
data object EmptyArgument : Parcelable

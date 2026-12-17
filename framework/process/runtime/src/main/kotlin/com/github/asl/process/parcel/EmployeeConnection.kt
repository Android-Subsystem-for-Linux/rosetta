package com.github.asl.process.parcel

import android.os.IBinder
import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class EmployeeConnection(val description: EmployeeDescription, val tradeEndpoint: IBinder) :
    Parcelable

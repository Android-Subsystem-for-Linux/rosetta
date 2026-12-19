package com.github.asl.parcel.tpm

import android.os.Parcelable
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/** Launch arguments for a container's host software TPM 2.0 Employee. */
@Parcelize
@Serializable
data class TpmArguments(val containerId: String, val stateName: String? = null) : Parcelable {
    init {
        require(containerId.isNotEmpty()) {
            "TpmArguments requires non-empty containerId"
        }
        stateName?.let { name ->
            require(isValidStateName(name)) {
                "Invalid TpmArguments stateName: '$name'"
            }
        }
    }

    companion object {
        private const val MAX_NAME_LENGTH = 64

        fun isValidStateName(name: String): Boolean {
            if (name.isEmpty() || name.length > MAX_NAME_LENGTH) return false
            if (name == "." || name == "..") return false
            return name.all { ch ->
                ch in 'a'..'z' || ch in 'A'..'Z' || ch in '0'..'9' ||
                    ch == '.' || ch == '_' || ch == '-'
            }
        }
    }
}

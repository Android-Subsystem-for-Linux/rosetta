package com.github.asl.sys.graphics

import android.os.Parcelable
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/** Launch arguments for a container's host Graphics Employee. */
@Parcelize
@Serializable
data class GraphicsArguments(val containerId: String, val vulkanDriverPath: String? = null) :
    Parcelable {
    init {
        require(containerId.isNotEmpty()) {
            "GraphicsArguments requires non-empty containerId"
        }
        vulkanDriverPath?.let { path ->
            require(isValidAbsoluteFilePath(path)) {
                "Invalid GraphicsArguments vulkanDriverPath: '$path'"
            }
        }
    }

    companion object {
        fun isValidAbsoluteFilePath(path: String): Boolean {
            if (path.isEmpty() || path.indexOf('\u0000') >= 0) return false
            if (!path.startsWith('/') || path.endsWith('/')) return false
            val parts = path.split('/')
            if (parts.any { it == ".." }) return false
            val last = parts.last()
            return last.isNotEmpty() && last != "."
        }
    }
}

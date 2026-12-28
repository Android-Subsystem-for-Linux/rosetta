package com.github.asl.sys.graphics

import android.os.Parcelable
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/** Launch arguments for a container's host Graphics Employee. */
@Parcelize
@Serializable
data class GraphicsArguments(val containerId: String, val vulkanDriverSpec: String? = null) :
    Parcelable {
    init {
        require(containerId.isNotEmpty()) {
            "GraphicsArguments requires non-empty containerId"
        }
        vulkanDriverSpec?.let { spec ->
            require(VulkanDriverCatalog.isValidSpec(spec)) {
                "Invalid GraphicsArguments vulkanDriverSpec: '$spec'"
            }
        }
    }
}

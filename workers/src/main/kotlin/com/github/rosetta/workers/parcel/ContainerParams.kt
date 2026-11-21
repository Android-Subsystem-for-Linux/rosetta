/* createContainer 入参。containerId 由客户端选定(OCI/runsc 语义);
 * rootPath/env 从 specJson 派生,不单列(可推导参数禁止)。 */
package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class ContainerParams(
    val containerId: String,
    val specJson: String,
    val bundlePath: String? = null,
) : Parcelable

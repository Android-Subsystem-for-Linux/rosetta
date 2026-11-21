/* createContainer 入参。containerId 由客户端选定(OCI/runsc 语义);
 * rootPath/env 从 specJson 派生,不单列(可推导参数禁止)。rootfs 与 containerd
 * CreateTaskRequest.rootfs 相同:给出时由它组装根文件系统,spec 的 root.path 不使用。 */
package com.github.rosetta.workers.parcel

import android.os.Parcelable
import com.github.rosetta.proto.hosted.Rootfs
import kotlinx.parcelize.Parcelize

@Parcelize
data class ContainerParams(
    val containerId: String,
    val specJson: String,
    val bundlePath: String? = null,
    val rootfs: Rootfs? = null,
) : Parcelable

package com.github.rosetta.workers.parcel

import android.os.ParcelFileDescriptor
import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/* attachMounts 的逐项回包:LISAFS socketpair 端点 + 该挂载是否单文件
 * (对齐现行 Go GoferMount{FD, IsFile})。fd 所有权随 transact 移交接收方。 */
@Parcelize
data class MountResult(
    val fd: ParcelFileDescriptor,
    val isFile: Boolean,
) : Parcelable

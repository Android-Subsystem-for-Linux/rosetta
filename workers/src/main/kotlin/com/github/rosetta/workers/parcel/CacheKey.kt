package com.github.rosetta.workers.parcel

import android.os.Parcelable
import com.github.rosetta.a64shim.CacheReference
import kotlinx.parcelize.Parcelize

/** 固定内容键,不携带路径或调用方选择的容器作用域。 */
@Parcelize
data class CacheKey(val translator: String, val configuration: String,
    val source: String, val pageOffset: Int) : Parcelable {
    fun token(): String {
        for (digest in listOf(translator, configuration, source)) {
            require(digest.length == 32 && digest.all { it in '0'..'9' || it in 'a'..'f' })
        }
        require(pageOffset in 0..4095)
        return "$translator-$configuration-$source-${pageOffset.toString(16).padStart(3, '0')}.a64"
    }

    companion object {
        fun fromNative(key: CacheReference) = CacheKey(key.translator, key.configuration,
            key.source, key.pageOffset.toInt())
    }
}

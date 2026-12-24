package com.github.asl.container

import com.github.asl.foundation.os.ProcessContext
import com.github.asl.foundation.split.SplitServiceCache
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * Discovers installed [HostFontImage] SPI contributors via [SplitServiceCache], validates their
 * mount IDs and APK asset names, and encodes the sorted list as JSON for Sentry `Boot`.
 */
class HostFontImageRegistry private constructor(
    private val cache: SplitServiceCache<List<HostFontImage>>,
) {
    constructor(images: Iterable<HostFontImage>) : this(SplitServiceCache.static(normalize(images)))

    internal constructor(
        fingerprintProvider: () -> String,
        loader: () -> Iterable<HostFontImage>,
    ) : this(
        SplitServiceCache.dynamic(
            inMemoryFingerprint = fingerprintProvider,
            loader = { normalize(loader()) },
        ),
    )

    fun list(): List<HostFontImage> = cache.get(checkLive = true)

    fun encodeJson(): String {
        val entries = list().map { EncodedEntry(id = it.id, imageName = it.imageName) }
        return json.encodeToString(entries)
    }

    @Serializable
    private data class EncodedEntry(
        val id: String,
        @SerialName("image_name") val imageName: String,
    )

    companion object {
        private val ID_PATTERN = Regex("^[A-Za-z0-9._-]+$")
        private val json = Json

        fun discover(): HostFontImageRegistry = HostFontImageRegistry(
            cache = SplitServiceCache.discover(HostFontImage::class.java, ::normalize),
        )

        private fun normalize(images: Iterable<HostFontImage>): List<HostFontImage> {
            val seen = HashSet<String>()
            val sorted = images.sortedBy { it.id }
            for (image in sorted) {
                require(
                    image.id.isNotEmpty() &&
                        image.id != "." &&
                        image.id != ".." &&
                        ID_PATTERN.matches(image.id),
                ) {
                    "Invalid HostFontImage id: ${image.id}"
                }
                check(seen.add(image.id)) {
                    "Duplicate HostFontImage id: ${image.id}"
                }
                ProcessContext.validateAssetName(image.imageName)
            }
            return sorted
        }
    }
}

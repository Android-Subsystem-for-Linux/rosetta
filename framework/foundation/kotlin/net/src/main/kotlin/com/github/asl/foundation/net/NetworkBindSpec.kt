package com.github.asl.foundation.net

/**
 * 容器级网络绑定目标（OCI annotation `dev.asl.network.bind`），与 Go 侧
 * `gateway.ParseNetworkBind` 保持同一白名单与 Linux `dev_valid_name` 校验规则。
 */
sealed interface NetworkBindSpec {
    val annotationValue: String

    enum class Transport(override val annotationValue: String) : NetworkBindSpec {
        WIFI("wifi"),
        CELLULAR("cellular"),
        ETHERNET("ethernet"),
        VPN("vpn"),
        BLUETOOTH("bluetooth"),
        USB("usb"),
    }

    data class Interface(val name: String) : NetworkBindSpec {
        override val annotationValue: String
            get() = "$IFACE_PREFIX$name"
    }

    companion object {
        const val ANNOTATION_KEY: String = "dev.asl.network.bind"
        private const val IFACE_PREFIX = "iface:"
        private const val MAX_IFACE_BYTES = 15

        fun parse(raw: String): NetworkBindSpec {
            Transport.entries.firstOrNull { it.annotationValue == raw }?.let { return it }
            if (raw.startsWith(IFACE_PREFIX)) {
                val name = raw.removePrefix(IFACE_PREFIX)
                require(isValidNetDevName(name)) {
                    "非法的网络接口名 '$name'，长度须为 1..15 字节且不含空白、'/' 或 ':'"
                }
                return Interface(name)
            }
            throw IllegalArgumentException(
                "未知的网络绑定目标 '$raw'，可用 wifi、cellular、ethernet、vpn、bluetooth、usb 或 iface:<接口名>",
            )
        }

        private fun isValidNetDevName(name: String): Boolean {
            if (name.isEmpty() || name == "." || name == "..") return false
            val bytes = name.toByteArray(Charsets.UTF_8)
            if (bytes.size > MAX_IFACE_BYTES) return false
            for (b in bytes) {
                val u = b.toInt() and 0xff
                if (u <= 0x20 || u == 0x7f || u == '/'.code || u == ':'.code) return false
            }
            return name.none { it.isWhitespace() }
        }
    }
}

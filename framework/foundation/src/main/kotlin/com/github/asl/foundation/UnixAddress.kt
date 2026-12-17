package com.github.asl.foundation

import android.net.LocalSocketAddress
import java.io.File
import java.net.SocketAddress

/**
 * AF_UNIX 地址。
 *
 * 实现边界(已核对 AOSP 源码 LocalSocketAddress.java):
 * 该类只持有 (name, namespace),【没有实现 equals/hashCode】,
 * 相等性在此按 name + namespace 自实现。
 *
 * 三个命名空间见 LocalSocketAddress.Namespace:
 *  - ABSTRACT   —— Linux 抽象命名空间(不占文件系统,进程无关)
 *  - RESERVED   —— /dev/socket,仅 init 可创建(普通应用只能 connect)
 *  - FILESYSTEM —— 普通文件系统路径(bind 生成 socket 文件,需自行清理)
 */
class UnixAddress(internal val address: LocalSocketAddress) : SocketAddress() {

    init {
        val bytes = address.name.toByteArray(Charsets.UTF_8)
        require(bytes.size in 1..MAX_NAME_BYTES) {
            "AF_UNIX 地址长度须为 1..$MAX_NAME_BYTES 字节(当前 ${bytes.size}): ${address.name}"
        }
        if (address.namespace == LocalSocketAddress.Namespace.FILESYSTEM) {
            require(!address.name.contains('\u0000')) { "文件系统地址不得含 NUL: ${address.name}" }
        }
    }

    constructor(
        name: String,
        namespace: LocalSocketAddress.Namespace = LocalSocketAddress.Namespace.ABSTRACT,
    ) : this(LocalSocketAddress(name, namespace))

    companion object {
        /**
         * sockaddr_un.sun_path 上限 108 字节;abstract 需 1 字节前导 NUL、
         * 文件系统路径需 1 字节结尾 NUL,故统一按 107 收紧(bionic
         * socket_make_sockaddr_un 行为)。
         */
        private const val MAX_NAME_BYTES = 107

        /** Linux 抽象命名空间地址(等价于 toString 的 "@" 前缀形态)。 */
        @JvmStatic
        fun ofAbstract(name: String): UnixAddress =
            UnixAddress(name, LocalSocketAddress.Namespace.ABSTRACT)

        /** 文件系统路径地址。 */
        @JvmStatic
        fun ofFilesystem(path: String): UnixAddress =
            UnixAddress(path, LocalSocketAddress.Namespace.FILESYSTEM)

        /** 文件系统路径地址(File 形态)。 */
        @JvmStatic
        fun ofFile(file: File): UnixAddress = ofFilesystem(file.absolutePath)
    }

    /** 抽象空间以 "@name" 表示(junixsocket 惯例),其余返回原始 name。 */
    override fun toString(): String = if (address.namespace ==
        LocalSocketAddress.Namespace.ABSTRACT
    ) {
        "@${address.name}"
    } else {
        address.name
    }

    override fun equals(other: Any?): Boolean = this === other ||
        (
            other is UnixAddress && address.name == other.address.name &&
                address.namespace == other.address.namespace
            )

    override fun hashCode(): Int = 31 * address.name.hashCode() + address.namespace.hashCode()
}

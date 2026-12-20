package com.github.asl.foundation.uds

import com.github.asl.foundation.bindings.NativeUnixAddress
import com.github.asl.foundation.bindings.NativeUnixNamespace
import java.io.File
import java.net.SocketAddress

/**
 * AF_UNIX endpoint address supporting Linux abstract, filesystem, and Android `/dev/socket`
 * reserved namespaces.
 */
class UnixAddress(val name: String, val namespace: Namespace = Namespace.ABSTRACT) :
    SocketAddress() {

    enum class Namespace {
        ABSTRACT,
        FILESYSTEM,
        RESERVED,
    }

    init {
        val bytes = name.toByteArray(Charsets.UTF_8)
        require(bytes.size in 1..MAX_NAME_BYTES) {
            "AF_UNIX address length must be 1..$MAX_NAME_BYTES bytes (got ${bytes.size}): $name"
        }
        if (namespace != Namespace.ABSTRACT) {
            require(!name.contains('\u0000')) {
                "AF_UNIX path address must not contain NUL: $name"
            }
        }
        if (namespace == Namespace.RESERVED) {
            val fullLen = RESERVED_PREFIX_BYTES + bytes.size
            require(fullLen <= MAX_NAME_BYTES) {
                "AF_UNIX reserved path length $fullLen exceeds $MAX_NAME_BYTES: $name"
            }
        }
    }

    internal fun toNative(): NativeUnixAddress = NativeUnixAddress(
        name = name,
        namespace = when (namespace) {
            Namespace.ABSTRACT -> NativeUnixNamespace.ABSTRACT
            Namespace.FILESYSTEM -> NativeUnixNamespace.FILESYSTEM
            Namespace.RESERVED -> NativeUnixNamespace.RESERVED
        },
    )

    override fun toString(): String = when (namespace) {
        Namespace.ABSTRACT -> "@$name"
        Namespace.FILESYSTEM -> name
        Namespace.RESERVED -> "/dev/socket/$name"
    }

    override fun equals(other: Any?): Boolean = this === other ||
        (other is UnixAddress && name == other.name && namespace == other.namespace)

    override fun hashCode(): Int = 31 * name.hashCode() + namespace.hashCode()

    companion object {
        // sockaddr_un.sun_path is 108 bytes; reserve 1 byte for leading NUL (abstract) or
        // trailing NUL (filesystem/reserved).
        private const val MAX_NAME_BYTES = 107
        private const val RESERVED_PREFIX_BYTES = "/dev/socket/".length

        @JvmStatic
        fun ofAbstract(name: String): UnixAddress = UnixAddress(name, Namespace.ABSTRACT)

        @JvmStatic
        fun ofFilesystem(path: String): UnixAddress = UnixAddress(path, Namespace.FILESYSTEM)

        @JvmStatic
        fun ofReserved(name: String): UnixAddress = UnixAddress(name, Namespace.RESERVED)

        @JvmStatic
        fun ofFile(file: File): UnixAddress = ofFilesystem(file.absolutePath)
    }
}

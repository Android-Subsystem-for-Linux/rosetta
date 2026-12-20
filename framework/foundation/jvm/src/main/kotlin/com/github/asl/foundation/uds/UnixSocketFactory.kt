/*
 * UnixSocketFactory.kt —— 连接侧工厂(对标 junixsocket 的 FixedAddressSocketFactory)。
 * OkHttp 经 socketFactory 建未连接 socket,再以解析出的 InetSocketAddress
 * 调 connect;本工厂的 socket 忽略该地址,一律连接构造时给定的 [target]。
 * AF_UNIX 无 host:port 语义,带参接口方法一律抛 IOException。
 */
package com.github.asl.foundation.uds

import java.net.InetAddress
import java.net.Socket
import javax.net.SocketFactory

class UnixSocketFactory(private val target: UnixAddress) : SocketFactory() {

    /** 未连接 socket(供 transport 自行 connect)。 */
    override fun createSocket(): Socket = UnixSocket.forTarget(target)

    override fun createSocket(host: String, port: Int): Socket = UnixSocket.unsupported()

    override fun createSocket(
        host: String,
        port: Int,
        localHost: InetAddress?,
        localPort: Int,
    ): Socket = UnixSocket.unsupported()

    override fun createSocket(host: InetAddress?, port: Int): Socket = UnixSocket.unsupported()

    override fun createSocket(
        address: InetAddress?,
        port: Int,
        localAddress: InetAddress?,
        localPort: Int,
    ): Socket = UnixSocket.unsupported()
}

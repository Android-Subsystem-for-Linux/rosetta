/*
 * UnixSocketFactory.kt —— 连接侧工厂(对标 AFUNIXSocketFactory)。
 * 无参形态供 OkHttp/grpc 经 socketFactory 建未连接 socket(connect
 * 由 transport 调用)。AF_UNIX 无 host:port 语义,带参接口方法一律
 * 抛 IOException;UnixAddress 形态为本库扩展。
 */
package com.github.rosetta.uds

import java.net.InetAddress
import java.net.Socket
import javax.net.SocketFactory

class UnixSocketFactory : SocketFactory() {

    /** 未连接 socket(供 transport 自行 connect)。 */
    override fun createSocket(): Socket = UnixSocket.newInstance()

    override fun createSocket(host: String, port: Int): Socket = unsupported()
    override fun createSocket(
        host: String,
        port: Int,
        localHost: InetAddress?,
        localPort: Int,
    ): Socket = unsupported()
    override fun createSocket(host: InetAddress?, port: Int): Socket = unsupported()
    override fun createSocket(
        address: InetAddress?,
        port: Int,
        localAddress: InetAddress?,
        localPort: Int,
    ): Socket = unsupported()
}

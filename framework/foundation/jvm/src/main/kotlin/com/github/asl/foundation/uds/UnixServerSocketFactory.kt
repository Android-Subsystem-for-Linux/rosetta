/*
 * UnixServerSocketFactory.kt —— 监听侧工厂(自研 junixsocket 替代;
 * 对标 AFUNIXServerSocketFactory)。无参形态供 grpc-okhttp
 * OkHttpServerBuilder.forPort(address) 经 socketFactory 建监听
 * socket 用(bind 由 transport 调用,backlog 语义见
 * UnixServerSocket 头部注释)。AF_UNIX 无端口语义,带参接口方法
 * 一律抛 IOException;UnixAddress 形态为本库扩展。
 */
package com.github.asl.foundation.uds

import java.net.InetAddress
import java.net.ServerSocket
import javax.net.ServerSocketFactory

class UnixServerSocketFactory : ServerSocketFactory() {

    /** 未绑定监听 socket(供 transport 自行 bind)。 */
    override fun createServerSocket(): ServerSocket = UnixServerSocket.newInstance()

    override fun createServerSocket(port: Int): ServerSocket = UnixSocket.unsupported()

    override fun createServerSocket(port: Int, backlog: Int): ServerSocket =
        UnixSocket.unsupported()

    override fun createServerSocket(
        port: Int,
        backlog: Int,
        ifAddress: InetAddress?,
    ): ServerSocket = UnixSocket.unsupported()
}

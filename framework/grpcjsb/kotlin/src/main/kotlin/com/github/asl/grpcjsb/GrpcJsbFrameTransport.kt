package com.github.asl.grpcjsb

/** Delivers serialized `grpcjsb.ServerFrame` bytes to the remote JavaScript/TypeScript peer. */
fun interface GrpcJsbFrameTransport {
    fun sendServerFrame(frameBytes: ByteArray)
}

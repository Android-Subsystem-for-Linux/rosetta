package com.github.asl.devtools

import com.google.protobuf.ByteString
import com.google.protobuf.Empty
import io.grpc.InsecureServerCredentials
import io.grpc.Metadata
import io.grpc.ServerCall
import io.grpc.ServerCallHandler
import io.grpc.ServerInterceptor
import io.grpc.okhttp.OkHttpServerBuilder
import java.io.ByteArrayInputStream
import java.io.File
import java.io.FileOutputStream
import java.nio.channels.Channels
import java.util.concurrent.atomic.AtomicReference
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class DevToolsSessionTest {
    @Test
    fun attachSendsTokenHeaderAndStartupFailureEmitsErrorAndExitOne() = runBlocking {
        val seenToken = AtomicReference<String?>()
        val received = mutableListOf<UpFrame>()
        val tokenKey = Metadata.Key.of("x-asl-token", Metadata.ASCII_STRING_MARSHALLER)
        val service = object : DevToolsEdgeGrpcKt.DevToolsEdgeCoroutineImplBase() {
            override fun attach(requests: Flow<UpFrame>): Flow<DownFrame> = flow {
                requests.toList(received)
            }
        }
        val server = OkHttpServerBuilder.forPort(0, InsecureServerCredentials.create())
            .addService(service)
            .intercept(
                object : ServerInterceptor {
                    override fun <ReqT : Any?, RespT : Any?> interceptCall(
                        call: ServerCall<ReqT, RespT>,
                        headers: Metadata,
                        next: ServerCallHandler<ReqT, RespT>,
                    ): ServerCall.Listener<ReqT> {
                        seenToken.set(headers.get(tokenKey))
                        return next.startCall(call, headers)
                    }
                },
            )
            .build()
            .start()
        try {
            val connector = SupervisorConnector(this)
            val session = DevToolsSession(connector, server.port, "secret-token")
            session.run(5.seconds)
            assertEquals("secret-token", seenToken.get())
            assertEquals(2, received.size)
            assertEquals(UpFrame.KindCase.ERROR, received[0].kindCase)
            assertEquals(UpFrame.KindCase.EXIT, received[1].kindCase)
            assertEquals(1, received[1].exit.code)
        } finally {
            server.shutdownNow()
        }
    }

    @Test
    fun relayOutputSplitsLargePayloadsAcrossStdoutAndStderr() = runBlocking {
        val session = DevToolsSession(SupervisorConnector(this), port = 0, token = "t")
        val payload = ByteArray(40_000) { (it % 251).toByte() }

        session.relayOutput(Channels.newChannel(ByteArrayInputStream(payload)), stderr = false)
        val stdoutFrames = mutableListOf<UpFrame>()
        while (true) {
            stdoutFrames.add(session.output.tryReceive().getOrNull() ?: break)
        }
        assertTrue(stdoutFrames.size >= 3)
        assertTrue(stdoutFrames.all { it.kindCase == UpFrame.KindCase.STDOUT })
        val mergedStdout = stdoutFrames.fold(ByteString.EMPTY) { acc, f -> acc.concat(f.stdout) }
        assertArrayEquals(payload, mergedStdout.toByteArray())

        val errBytes = "boom".toByteArray()
        session.relayOutput(Channels.newChannel(ByteArrayInputStream(errBytes)), stderr = true)
        val errFrame = session.output.receive()
        assertEquals(UpFrame.KindCase.STDERR, errFrame.kindCase)
        assertArrayEquals(errBytes, errFrame.stderr.toByteArray())
    }

    @Test
    fun relayInputWritesAllChunksAndInvokesEndOnEof() = runBlocking {
        val session = DevToolsSession(SupervisorConnector(this), port = 0, token = "t")
        session.input.send(
            DownFrame.newBuilder().setStdin(ByteString.copyFromUtf8("hello ")).build(),
        )
        session.input.send(
            DownFrame.newBuilder().setStdin(ByteString.copyFromUtf8("world")).build(),
        )
        session.input.send(
            DownFrame.newBuilder().setStdinEof(Empty.getDefaultInstance()).build(),
        )
        session.input.close()

        val temp = File.createTempFile("devtools-relay", ".bin")
        var ended = false
        try {
            FileOutputStream(temp).channel.use { channel ->
                session.relayInput(channel) { ended = true }
            }
            assertTrue(ended)
            assertEquals("hello world", temp.readText())
        } finally {
            temp.delete()
        }
    }

    @Test(expected = IllegalStateException::class)
    fun relayInputRejectsDataAfterStdinEof(): Unit = runBlocking {
        val session = DevToolsSession(SupervisorConnector(this), port = 0, token = "t")
        session.input.send(
            DownFrame.newBuilder().setStdinEof(Empty.getDefaultInstance()).build(),
        )
        session.input.send(
            DownFrame.newBuilder().setStdin(ByteString.copyFromUtf8("late")).build(),
        )
        session.input.close()

        val temp = File.createTempFile("devtools-relay-eof", ".bin")
        try {
            FileOutputStream(temp).channel.use { channel ->
                session.relayInput(channel) {}
            }
        } finally {
            temp.delete()
        }
    }
}

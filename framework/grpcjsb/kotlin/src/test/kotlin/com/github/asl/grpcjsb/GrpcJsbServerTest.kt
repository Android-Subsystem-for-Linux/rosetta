package com.github.asl.grpcjsb

import com.github.asl.foundation.split.SplitServiceCache
import com.github.asl.grpcjsb.proto.ClientFrame
import com.github.asl.grpcjsb.proto.MetadataEntry
import com.github.asl.grpcjsb.proto.ServerFrame
import com.github.asl.grpcjsb.proto.StartCall
import com.github.asl.grpcjsb.test.EchoRequest
import com.github.asl.grpcjsb.test.EchoResponse
import com.github.asl.grpcjsb.test.EchoServiceGrpcKt
import com.google.protobuf.ByteString
import io.grpc.Attributes
import io.grpc.Context
import io.grpc.ForwardingServerCall
import io.grpc.Metadata
import io.grpc.ServerCall
import io.grpc.ServerCallHandler
import io.grpc.ServerInterceptor
import io.grpc.Status
import io.grpc.StatusException
import java.util.Locale
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.map
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class GrpcJsbServerTest {
    private class TestEchoService(
        private val onHangEntered: (() -> Unit)? = null,
        private val onCancelObserved: (() -> Unit)? = null,
        private val onDeadlineObserved: ((Boolean) -> Unit)? = null,
    ) : EchoServiceGrpcKt.EchoServiceCoroutineImplBase(Dispatchers.IO) {
        override suspend fun unary(request: EchoRequest): EchoResponse {
            if (request.text == "boom") {
                throw StatusException(
                    Status.INVALID_ARGUMENT.withDescription("rejected boom"),
                    Metadata().apply {
                        put(Metadata.Key.of("x-err", Metadata.ASCII_STRING_MARSHALLER), "yes")
                    },
                )
            }
            if (request.text == "hang") {
                onDeadlineObserved?.invoke(Context.current().deadline != null)
                onHangEntered?.invoke()
                try {
                    delay(10.seconds)
                } catch (cancelled: CancellationException) {
                    onCancelObserved?.invoke()
                    throw cancelled
                }
            }
            return EchoResponse.newBuilder()
                .setText("echo:${request.text}")
                .setPayload(request.payload)
                .setIndex(request.count)
                .build()
        }

        override fun serverStream(request: EchoRequest): Flow<EchoResponse> = flow {
            for (i in 0 until request.count) {
                emit(
                    EchoResponse.newBuilder()
                        .setText("${request.text}#$i")
                        .setIndex(i)
                        .build(),
                )
            }
        }

        override suspend fun clientStream(requests: Flow<EchoRequest>): EchoResponse {
            val parts = ArrayList<String>()
            var total = 0
            requests.collect { req ->
                parts += req.text
                total += req.count
            }
            return EchoResponse.newBuilder()
                .setText(parts.joinToString("+"))
                .setIndex(total)
                .build()
        }

        override fun bidiStream(requests: Flow<EchoRequest>): Flow<EchoResponse> =
            requests.map { req ->
                EchoResponse.newBuilder()
                    .setText(req.text.uppercase(Locale.ROOT))
                    .setIndex(req.count * 2)
                    .build()
            }
    }

    private class FrameCollector {
        private val frames = CopyOnWriteArrayList<ServerFrame>()
        private val closedStreams = java.util.concurrent.ConcurrentHashMap<Int, CountDownLatch>()

        val transport = GrpcJsbFrameTransport { bytes ->
            val frame = ServerFrame.parseFrom(bytes)
            frames += frame
            if (frame.kindCase == ServerFrame.KindCase.CLOSE) {
                closedStreams.computeIfAbsent(frame.streamId) { CountDownLatch(1) }.countDown()
            }
        }

        fun awaitClose(streamId: Int): List<ServerFrame> {
            val latch = closedStreams.computeIfAbsent(streamId) { CountDownLatch(1) }
            assertTrue(
                "Timed out waiting for stream $streamId close",
                latch.await(5, TimeUnit.SECONDS),
            )
            return frames.filter { it.streamId == streamId }
        }
    }

    @Test
    fun unaryAndMetadataAndErrorsWork() {
        val observedAscii = AtomicReference<String>()
        val observedBin = AtomicReference<ByteArray>()
        val readyCalled = AtomicBoolean(false)
        val asciiKey = Metadata.Key.of("x-req", Metadata.ASCII_STRING_MARSHALLER)
        val binKey = Metadata.Key.of("x-bin-bin", Metadata.BINARY_BYTE_MARSHALLER)
        val respKey = Metadata.Key.of("x-resp", Metadata.ASCII_STRING_MARSHALLER)
        val interceptor = object : ServerInterceptor {
            override fun <ReqT, RespT> interceptCall(
                call: ServerCall<ReqT, RespT>,
                headers: Metadata,
                next: ServerCallHandler<ReqT, RespT>,
            ): ServerCall.Listener<ReqT> {
                observedAscii.set(headers.get(asciiKey))
                observedBin.set(headers.get(binKey))
                val wrapped =
                    object : ForwardingServerCall.SimpleForwardingServerCall<ReqT, RespT>(call) {
                        override fun sendHeaders(responseHeaders: Metadata) {
                            responseHeaders.put(respKey, "ok-header")
                            super.sendHeaders(responseHeaders)
                        }
                    }
                val delegate = next.startCall(wrapped, headers)
                return object : ServerCall.Listener<ReqT>() {
                    override fun onMessage(message: ReqT) = delegate.onMessage(message)

                    override fun onHalfClose() = delegate.onHalfClose()

                    override fun onCancel() = delegate.onCancel()

                    override fun onComplete() = delegate.onComplete()

                    override fun onReady() {
                        readyCalled.set(true)
                        delegate.onReady()
                    }
                }
            }
        }

        val server = GrpcJsbServer.builder()
            .addService(TestEchoService())
            .intercept(interceptor)
            .build()
        server.start()
        val collector = FrameCollector()
        val conn = server.openConnection(collector.transport, Attributes.EMPTY, "http://127.0.0.1")

        // 1. Unary OK with ASCII + binary headers and binary payload.
        val payload = byteArrayOf(1, 2, 3, 42, -1)
        val req = EchoRequest.newBuilder()
            .setText("hello")
            .setPayload(ByteString.copyFrom(payload))
            .setCount(7)
            .build()
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(1)
                .setStart(
                    StartCall.newBuilder()
                        .setMethod("grpcjsb.test.EchoService/Unary")
                        .addHeaders(MetadataEntry.newBuilder().setKey("x-req").setText("val"))
                        .addHeaders(
                            MetadataEntry.newBuilder()
                                .setKey("x-bin-bin")
                                .setBinary(ByteString.copyFrom(byteArrayOf(9, 8, 7))),
                        ),
                )
                .build()
                .toByteArray(),
        )
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(1)
                .setMessage(req.toByteString())
                .build()
                .toByteArray(),
        )
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(1)
                .setHalfClose(true)
                .build()
                .toByteArray(),
        )

        val okFrames = collector.awaitClose(1)
        assertTrue("Expected ServerCall.Listener.onReady to fire", readyCalled.get())
        assertEquals("val", observedAscii.get())
        assertArrayEquals(byteArrayOf(9, 8, 7), observedBin.get())
        val headersFrame = okFrames.first { it.kindCase == ServerFrame.KindCase.HEADERS }
        assertEquals(
            "ok-header",
            headersFrame.headers.headersList.single { it.key == "x-resp" }.text,
        )
        val msgFrame = okFrames.first { it.kindCase == ServerFrame.KindCase.MESSAGE }
        val resp = EchoResponse.parseFrom(msgFrame.message)
        assertEquals("echo:hello", resp.text)
        assertArrayEquals(payload, resp.payload.toByteArray())
        assertEquals(7, resp.index)
        val closeFrame = okFrames.last { it.kindCase == ServerFrame.KindCase.CLOSE }
        assertEquals(Status.Code.OK.value(), closeFrame.close.statusCode)

        // 2. StatusException with trailers.
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(2)
                .setStart(StartCall.newBuilder().setMethod("grpcjsb.test.EchoService/Unary"))
                .build()
                .toByteArray(),
        )
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(2)
                .setMessage(EchoRequest.newBuilder().setText("boom").build().toByteString())
                .build()
                .toByteArray(),
        )
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(2)
                .setHalfClose(true)
                .build()
                .toByteArray(),
        )
        val errClose = collector.awaitClose(2).last { it.kindCase == ServerFrame.KindCase.CLOSE }
        assertEquals(Status.Code.INVALID_ARGUMENT.value(), errClose.close.statusCode)
        assertEquals("rejected boom", errClose.close.statusMessage)
        assertEquals("yes", errClose.close.trailersList.single { it.key == "x-err" }.text)

        // 3. Unknown method -> UNIMPLEMENTED.
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(3)
                .setStart(StartCall.newBuilder().setMethod("grpcjsb.test.Missing/NoSuch"))
                .build()
                .toByteArray(),
        )
        val missingClose =
            collector.awaitClose(3).last { it.kindCase == ServerFrame.KindCase.CLOSE }
        assertEquals(Status.Code.UNIMPLEMENTED.value(), missingClose.close.statusCode)

        conn.close()
        server.shutdown()
        assertTrue(server.awaitTermination(5, TimeUnit.SECONDS))
    }

    @Test
    fun serverClientAndBidiStreamingWork() {
        val server = GrpcJsbServer.builder()
            .addService(TestEchoService())
            .build()
        server.start()
        val collector = FrameCollector()
        val conn = server.openConnection(collector.transport)

        // Server streaming.
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(10)
                .setStart(StartCall.newBuilder().setMethod("grpcjsb.test.EchoService/ServerStream"))
                .build()
                .toByteArray(),
        )
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(10)
                .setMessage(
                    EchoRequest.newBuilder().setText("s").setCount(3).build().toByteString(),
                )
                .build()
                .toByteArray(),
        )
        conn.onClientFrame(
            ClientFrame.newBuilder().setStreamId(10).setHalfClose(true).build().toByteArray(),
        )
        val serverStreamMsgs = collector.awaitClose(10)
            .filter { it.kindCase == ServerFrame.KindCase.MESSAGE }
            .map { EchoResponse.parseFrom(it.message).text }
        assertEquals(listOf("s#0", "s#1", "s#2"), serverStreamMsgs)

        // Client streaming.
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(11)
                .setStart(StartCall.newBuilder().setMethod("grpcjsb.test.EchoService/ClientStream"))
                .build()
                .toByteArray(),
        )
        for ((text, count) in listOf("a" to 2, "b" to 3, "c" to 5)) {
            conn.onClientFrame(
                ClientFrame.newBuilder()
                    .setStreamId(11)
                    .setMessage(
                        EchoRequest.newBuilder()
                            .setText(text)
                            .setCount(count)
                            .build()
                            .toByteString(),
                    )
                    .build()
                    .toByteArray(),
            )
        }
        conn.onClientFrame(
            ClientFrame.newBuilder().setStreamId(11).setHalfClose(true).build().toByteArray(),
        )
        val clientStreamResp = EchoResponse.parseFrom(
            collector.awaitClose(11).first { it.kindCase == ServerFrame.KindCase.MESSAGE }.message,
        )
        assertEquals("a+b+c", clientStreamResp.text)
        assertEquals(10, clientStreamResp.index)

        // Bidi streaming.
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(12)
                .setStart(StartCall.newBuilder().setMethod("grpcjsb.test.EchoService/BidiStream"))
                .build()
                .toByteArray(),
        )
        for ((text, count) in listOf("hi" to 1, "bye" to 4)) {
            conn.onClientFrame(
                ClientFrame.newBuilder()
                    .setStreamId(12)
                    .setMessage(
                        EchoRequest.newBuilder()
                            .setText(text)
                            .setCount(count)
                            .build()
                            .toByteString(),
                    )
                    .build()
                    .toByteArray(),
            )
        }
        conn.onClientFrame(
            ClientFrame.newBuilder().setStreamId(12).setHalfClose(true).build().toByteArray(),
        )
        val bidiMsgs = collector.awaitClose(12)
            .filter { it.kindCase == ServerFrame.KindCase.MESSAGE }
            .map { EchoResponse.parseFrom(it.message) }
            .map { it.text to it.index }
        assertEquals(listOf("HI" to 2, "BYE" to 8), bidiMsgs)

        conn.close()
        server.shutdownNow()
        assertTrue(server.awaitTermination(5, TimeUnit.SECONDS))
    }

    @Test
    fun clientCancelAndConnectionCloseCancelCoroutines() {
        val enteredLatch = CountDownLatch(2)
        val cancelLatch = CountDownLatch(2)
        val server = GrpcJsbServer.builder()
            .addService(
                TestEchoService(
                    onHangEntered = { enteredLatch.countDown() },
                    onCancelObserved = { cancelLatch.countDown() },
                ),
            )
            .build()
        server.start()
        val collector = FrameCollector()
        val conn = server.openConnection(collector.transport)

        for (streamId in listOf(20, 21)) {
            conn.onClientFrame(
                ClientFrame.newBuilder()
                    .setStreamId(streamId)
                    .setStart(StartCall.newBuilder().setMethod("grpcjsb.test.EchoService/Unary"))
                    .build()
                    .toByteArray(),
            )
            conn.onClientFrame(
                ClientFrame.newBuilder()
                    .setStreamId(streamId)
                    .setMessage(EchoRequest.newBuilder().setText("hang").build().toByteString())
                    .build()
                    .toByteArray(),
            )
            conn.onClientFrame(
                ClientFrame.newBuilder()
                    .setStreamId(streamId)
                    .setHalfClose(true)
                    .build()
                    .toByteArray(),
            )
        }

        assertTrue("Both RPCs should enter suspend", enteredLatch.await(5, TimeUnit.SECONDS))
        conn.onClientFrame(
            ClientFrame.newBuilder().setStreamId(20).setCancel(true).build().toByteArray(),
        )
        conn.close()

        assertTrue(
            "Expected both suspended RPC coroutines to observe cancellation",
            cancelLatch.await(5, TimeUnit.SECONDS),
        )
        server.shutdown()
        assertTrue(server.awaitTermination(5, TimeUnit.SECONDS))
    }

    @Test
    fun deadlinePropagatesToContextAndClosesWithDeadlineExceeded() {
        val deadlineSeen = AtomicReference<Boolean>()
        val cancelLatch = CountDownLatch(1)
        val deadlineScheduler = Executors.newSingleThreadScheduledExecutor()
        try {
            val server = GrpcJsbServer.builder()
                .deadlineScheduler(deadlineScheduler)
                .addService(
                    TestEchoService(
                        onDeadlineObserved = { deadlineSeen.set(it) },
                        onCancelObserved = { cancelLatch.countDown() },
                    ),
                )
                .build()
            server.start()
            val collector = FrameCollector()
            val conn = server.openConnection(collector.transport)

            conn.onClientFrame(
                ClientFrame.newBuilder()
                    .setStreamId(40)
                    .setStart(
                        StartCall.newBuilder()
                            .setMethod("grpcjsb.test.EchoService/Unary")
                            .setTimeoutMs(80),
                    )
                    .build()
                    .toByteArray(),
            )
            conn.onClientFrame(
                ClientFrame.newBuilder()
                    .setStreamId(40)
                    .setMessage(EchoRequest.newBuilder().setText("hang").build().toByteString())
                    .build()
                    .toByteArray(),
            )
            conn.onClientFrame(
                ClientFrame.newBuilder().setStreamId(40).setHalfClose(true).build().toByteArray(),
            )

            val frames = collector.awaitClose(40)
            assertEquals(Status.Code.DEADLINE_EXCEEDED.value(), frames.last().close.statusCode)
            assertTrue(
                "Server coroutine should be cancelled on deadline",
                cancelLatch.await(5, TimeUnit.SECONDS),
            )
            assertNotNull(deadlineSeen.get())
            assertTrue("Context.current().deadline should be populated", deadlineSeen.get())

            conn.close()
            server.shutdownNow()
            assertTrue(server.awaitTermination(5, TimeUnit.SECONDS))
        } finally {
            deadlineScheduler.shutdownNow()
        }
    }

    @Test
    fun duplicateStaticMethodRegistrationFailsFast() {
        assertThrows(IllegalStateException::class.java) {
            GrpcJsbServer.builder()
                .addService(TestEchoService())
                .addService(TestEchoService())
                .build()
        }
    }

    @Test
    fun splitRegistryHotReloadsNewlyInstalledService() {
        val generation = AtomicInteger(0)
        val cache = SplitServiceCache.dynamic(
            inMemoryFingerprint = { "mem-v0" },
            liveFingerprint = { "live-v${generation.get()}" },
            loader = {
                if (generation.get() == 0) {
                    ServiceMethodIndex.fromBindables(emptyList())
                } else {
                    ServiceMethodIndex.fromBindables(listOf(TestEchoService()))
                }
            },
        )
        val registry = SplitHandlerRegistry(cache)
        val interceptedCalls = AtomicInteger(0)
        val countingInterceptor = object : ServerInterceptor {
            override fun <ReqT, RespT> interceptCall(
                call: ServerCall<ReqT, RespT>,
                headers: Metadata,
                next: ServerCallHandler<ReqT, RespT>,
            ): ServerCall.Listener<ReqT> {
                interceptedCalls.incrementAndGet()
                return next.startCall(call, headers)
            }
        }
        val server = GrpcJsbServer.builder()
            .fallbackHandlerRegistry(registry)
            .intercept(countingInterceptor)
            .build()
        server.start()
        val collector = FrameCollector()
        val conn = server.openConnection(collector.transport)

        // Before split install -> UNIMPLEMENTED.
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(30)
                .setStart(StartCall.newBuilder().setMethod("grpcjsb.test.EchoService/Unary"))
                .build()
                .toByteArray(),
        )
        assertEquals(
            Status.Code.UNIMPLEMENTED.value(),
            collector.awaitClose(30).last().close.statusCode,
        )

        // Simulate split APK installation changing live PackageManager fingerprint.
        generation.set(1)
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(31)
                .setStart(StartCall.newBuilder().setMethod("grpcjsb.test.EchoService/Unary"))
                .build()
                .toByteArray(),
        )
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(31)
                .setMessage(EchoRequest.newBuilder().setText("split").build().toByteString())
                .build()
                .toByteArray(),
        )
        conn.onClientFrame(
            ClientFrame.newBuilder().setStreamId(31).setHalfClose(true).build().toByteArray(),
        )
        val splitFrames = collector.awaitClose(31)
        assertEquals(Status.Code.OK.value(), splitFrames.last().close.statusCode)
        val splitResp = EchoResponse.parseFrom(
            splitFrames.first { it.kindCase == ServerFrame.KindCase.MESSAGE }.message,
        )
        assertEquals("echo:split", splitResp.text)
        assertEquals(1, interceptedCalls.get())

        conn.close()
        server.shutdownNow()
        assertTrue(server.awaitTermination(5, TimeUnit.SECONDS))
    }

    @Test
    fun duplicateStreamMalformedFrameBackpressureAndShutdownNowWork() {
        val hangEntered = CountDownLatch(1)
        val hangCancelled = CountDownLatch(1)
        val server = GrpcJsbServer.builder()
            .addService(
                TestEchoService(
                    onHangEntered = { hangEntered.countDown() },
                    onCancelObserved = { hangCancelled.countDown() },
                ),
            )
            .build()
        server.start()
        val collector = FrameCollector()
        val conn = server.openConnection(collector.transport)

        // Malformed protobuf frame is ignored without crashing the connection.
        conn.onClientFrame(byteArrayOf(0x0A, 0xFF.toByte()))

        // Start a hung stream, then reuse the same streamId -> ALREADY_EXISTS.
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(50)
                .setStart(StartCall.newBuilder().setMethod("grpcjsb.test.EchoService/Unary"))
                .build()
                .toByteArray(),
        )
        conn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(50)
                .setMessage(EchoRequest.newBuilder().setText("hang").build().toByteString())
                .build()
                .toByteArray(),
        )
        conn.onClientFrame(
            ClientFrame.newBuilder().setStreamId(50).setHalfClose(true).build().toByteArray(),
        )
        assertTrue(hangEntered.await(5, TimeUnit.SECONDS))

        // Duplicate streamId receives ALREADY_EXISTS (and overwrites nothing on active stream 50).
        val dupCollector = FrameCollector()
        val dupConn = server.openConnection(dupCollector.transport)
        dupConn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(51)
                .setStart(StartCall.newBuilder().setMethod("grpcjsb.test.EchoService/ClientStream"))
                .build()
                .toByteArray(),
        )
        dupConn.onClientFrame(
            ClientFrame.newBuilder()
                .setStreamId(51)
                .setStart(StartCall.newBuilder().setMethod("grpcjsb.test.EchoService/ClientStream"))
                .build()
                .toByteArray(),
        )
        assertEquals(
            Status.Code.ALREADY_EXISTS.value(),
            dupCollector.awaitClose(51).last().close.statusCode,
        )

        // Explicit request(n) backpressure on GrpcJsbServerCall delivers messages only on demand.
        val delivered = CopyOnWriteArrayList<String>()
        val directScheduler = Executors.newSingleThreadScheduledExecutor()
        try {
            @Suppress("UNCHECKED_CAST")
            val clientStreamDescriptor = TestEchoService().bindService().methods
                .first { it.methodDescriptor.bareMethodName == "ClientStream" }
                .methodDescriptor as io.grpc.MethodDescriptor<EchoRequest, EchoResponse>
            val directCall = GrpcJsbServerCall(
                streamId = 99,
                descriptor = clientStreamDescriptor,
                transport = dupCollector.transport,
                callAttributes = Attributes.EMPTY,
                callAuthority = null,
                delegateExecutor = Runnable::run,
                deadlineScheduler = directScheduler,
                timeoutMs = 0L,
                onTerminal = {},
            )
            directCall.start(
                object : ServerCallHandler<EchoRequest, EchoResponse> {
                    override fun startCall(
                        call: ServerCall<EchoRequest, EchoResponse>,
                        headers: Metadata,
                    ): ServerCall.Listener<EchoRequest> =
                        object : ServerCall.Listener<EchoRequest>() {
                            override fun onMessage(message: EchoRequest) {
                                delivered += message.text
                            }
                        }
                },
                Metadata(),
            )
            directCall.onClientMessage(
                EchoRequest.newBuilder().setText("one").build().toByteArray(),
            )
            directCall.onClientMessage(
                EchoRequest.newBuilder().setText("two").build().toByteArray(),
            )
            assertTrue(delivered.isEmpty())
            directCall.request(1)
            assertEquals(listOf("one"), delivered)
            directCall.request(1)
            assertEquals(listOf("one", "two"), delivered)
            directCall.close(Status.OK, Metadata())
        } finally {
            directScheduler.shutdownNow()
        }

        dupConn.close()
        // shutdownNow cancels active suspended stream 50 and terminates cleanly.
        server.shutdownNow()
        assertTrue(hangCancelled.await(5, TimeUnit.SECONDS))
        assertTrue(server.awaitTermination(5, TimeUnit.SECONDS))
    }
}

package buildtools.gobind.codegen

import buildtools.gobind.codegen.IrTestFixtures.buildCallbackKindsModule
import buildtools.gobind.codegen.IrTestFixtures.buildHandlesAndInterfacesModule
import buildtools.gobind.codegen.IrTestFixtures.buildOwnedBufferModule
import buildtools.gobind.codegen.IrTestFixtures.field
import buildtools.gobind.codegen.IrTestFixtures.fn
import buildtools.gobind.codegen.IrTestFixtures.handleRef
import buildtools.gobind.codegen.IrTestFixtures.ifaceRef
import buildtools.gobind.codegen.IrTestFixtures.param
import buildtools.gobind.codegen.IrTestFixtures.prim
import buildtools.gobind.codegen.IrTestFixtures.recRef
import buildtools.gobind.codegen.IrTestFixtures.sliceRef
import buildtools.gobind.ir.Handle
import buildtools.gobind.ir.Interface
import buildtools.gobind.ir.Module
import buildtools.gobind.ir.Package
import buildtools.gobind.ir.Primitive
import buildtools.gobind.ir.Record
import java.nio.file.Files
import java.util.zip.ZipFile
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class KotlinPoetEmitterTest {
    @Test
    fun emitsDirectBufferAndMixedWireParameterOrder() {
        val module = Module.newBuilder()
            .setLibName("sample")
            .setKotlinPackage("org.example.bind")
            .setRuntimePackage("org.example.rt")
            .addPackages(
                Package.newBuilder()
                    .setGoName("io")
                    .setGoImportPath("example.com/io")
                    .setKotlinPackage("org.example.bind.io")
                    .addFunctions(
                        fn("ReadInto", "readInto", 1, ret = prim(Primitive.UINT32))
                            .setDoc("Reads 100% of bytes */ safely.")
                            .addParams(param("flag", "flag", prim(Primitive.BOOL)))
                            .addParams(param("tag", "tag", prim(Primitive.STRING)))
                            .addParams(param("buf", "buf", prim(Primitive.BYTES), direct = true))
                            .addParams(param("off", "off", prim(Primitive.UINT64)))
                            .addParams(param("extra", "extra", prim(Primitive.BYTES))),
                    ),
            )
            .build()

        val out = KotlinPoetEmitter.emit(module)
        val native = out.files.getValue("org/example/bind/io/GobindNative.kt")
        assertTrue(
            native.contains(
                "Native.register(GobindNative::class.java, GobindModule.nativeLibrary)",
            ),
        )
        assertTrue(native.contains("fun ensureLoaded()"))
        assertTrue(
            native.contains(
                "p0: Byte,\n" +
                    "        p2Addr: Long,\n" +
                    "        p2Len: Int,\n" +
                    "        p3: Long,\n" +
                    "        argsAddr: Long,\n" +
                    "        argsLen: Int,\n" +
                    "        frameAddr: Long,\n" +
                    "    ): Int",
            ),
        )
        assertFalse(native.contains("ByteArray"))
        assertFalse(native.contains("LongArray"))
        assertFalse(native.contains("Pointer"))

        val funcs = out.files.getValue("org/example/bind/io/IoFunctions.kt")
        assertTrue(funcs.contains("buf: ByteBuffer"))
        assertTrue(funcs.contains("off: ULong"))
        assertTrue(funcs.contains("): UInt"))
        assertTrue(funcs.contains("Reference.reachabilityFence(buf)"))
        assertTrue(funcs.contains("Reads 100% of bytes * / safely."))
    }

    @Test
    fun emitsOwnedBufferParamsAndReturnsSyncAndAsync() {
        val out = KotlinPoetEmitter.emit(buildOwnedBufferModule())
        val native = out.files.getValue("org/example/bind/buf/GobindNative.kt")
        assertTrue(
            native.contains(
                "p0Addr: Long,\n" +
                    "        p0Len: Int,\n" +
                    "        p1Addr: Long,\n" +
                    "        p1Len: Int,\n" +
                    "        frameAddr: Long",
            ),
        )
        assertTrue(
            native.contains(
                "callId: Long,\n        p0Addr: Long,\n        p0Len: Int,\n    ): Long",
            ),
        )

        val funcs = out.files.getValue("org/example/bind/buf/BufFunctions.kt")
        assertTrue(funcs.contains("import org.example.rt.OwnedNativeBuffer"))

        val syncMerge = funcs.substringBefore("public suspend fun asyncTransform")
        assertTrue(
            syncMerge.contains(
                "fun syncMerge(a: OwnedNativeBuffer, b: OwnedNativeBuffer): OwnedNativeBuffer",
            ),
        )
        val retainA = syncMerge.indexOf("val __gobind_ptr_0 = a.borrowAddressAndRetain()")
        val retainB = syncMerge.indexOf("val __gobind_ptr_1 = b.borrowAddressAndRetain()")
        val takeOwned = syncMerge.indexOf(
            "return GoRuntime.takeSyncOwnedBuffer(__gobind_status, __gobind_frame)",
        )
        val releaseB = syncMerge.indexOf("b.releaseBorrow()")
        val releaseA = syncMerge.indexOf("a.releaseBorrow()")
        assertTrue(retainA in 0 until retainB)
        assertTrue(retainB < takeOwned)
        assertTrue(takeOwned < releaseB)
        assertTrue(releaseB < releaseA)

        val asyncTransform = funcs.substringAfter("public suspend fun asyncTransform")
            .substringBefore("public suspend fun asyncConsumeTwo")
        assertTrue(asyncTransform.contains("(src: OwnedNativeBuffer): OwnedNativeBuffer"))
        assertTrue(asyncTransform.contains("val __gobind_ptr_0 = src.borrowAddressAndRetain()"))
        assertTrue(asyncTransform.contains("return GoRuntime.awaitGoCallOwned("))
        assertTrue(asyncTransform.contains("onFinally = { src.releaseBorrow() },"))
        assertTrue(
            asyncTransform.contains(
                "GobindNative.gobind_m2(__gobind_callId, __gobind_ptr_0, __gobind_len_0)",
            ),
        )

        val asyncConsumeTwo = funcs.substringAfter("public suspend fun asyncConsumeTwo")
            .substringBefore("public suspend fun asyncProduce")
        assertTrue(asyncConsumeTwo.contains("catch (__gobind_err: Throwable)"))
        assertTrue(asyncConsumeTwo.contains("first.releaseBorrow()"))
        assertTrue(asyncConsumeTwo.contains("second.releaseBorrow()"))
        assertTrue(asyncConsumeTwo.contains("return GoRuntime.awaitGoCall("))

        val asyncProduce = funcs.substringAfter("public suspend fun asyncProduce")
        assertTrue(asyncProduce.contains("return GoRuntime.awaitGoCallOwned("))
        assertFalse(asyncProduce.contains("onFinally"))
    }

    @Test
    fun emitsRecordEncodedSizeEqualsHashCodeAndEmptyRecord() {
        val module = Module.newBuilder()
            .setLibName("sample")
            .setKotlinPackage("org.example.bind")
            .setRuntimePackage("org.example.rt")
            .addPackages(
                Package.newBuilder()
                    .setGoName("model")
                    .setGoImportPath("example.com/model")
                    .setKotlinPackage("org.example.bind.model")
                    .addRecords(
                        Record.newBuilder()
                            .setGoName("StreamDescriptors")
                            .addFields(field("MemoryFD", "memoryFD", prim(Primitive.INT32)))
                            .addFields(field("ControlFD", "controlFD", prim(Primitive.INT32)))
                            .addFields(field("Capacity", "capacity", prim(Primitive.INT32)))
                            .addFields(field("SlotBytes", "slotBytes", prim(Primitive.INT32))),
                    )
                    .addRecords(
                        Record.newBuilder()
                            .setGoName("Packet")
                            .addFields(field("ID", "id", prim(Primitive.UINT32)))
                            .addFields(field("Payload", "payload", prim(Primitive.BYTES)))
                            .addFields(field("Flags", "flags", prim(Primitive.UINT64))),
                    )
                    .addRecords(
                        Record.newBuilder()
                            .setGoName("BlobOnly")
                            .addFields(field("Raw", "raw", prim(Primitive.BYTES))),
                    )
                    .addRecords(Record.newBuilder().setGoName("EmptyMarker")),
            )
            .build()

        val out = KotlinPoetEmitter.emit(module)
        assertFalse(out.files.containsKey("org/example/bind/model/GobindNative.kt"))
        assertEquals("-keep class org.example.bind.GobindModule { *; }\n", out.proguard)

        val descriptors = out.files.getValue("org/example/bind/model/StreamDescriptors.kt")
        assertTrue(descriptors.contains("internal fun encodedSize(): Int = 16"))

        val packet = out.files.getValue("org/example/bind/model/Packet.kt")
        assertTrue(packet.contains("data class Packet("))
        assertTrue(
            packet.contains("internal fun encodedSize(): Int = 12 + 4 + (this.payload).size"),
        )
        assertTrue(packet.contains("this.payload.contentEquals(other.payload)"))
        assertTrue(packet.contains("this.payload.contentHashCode()"))

        val blobOnly = out.files.getValue("org/example/bind/model/BlobOnly.kt")
        assertTrue(blobOnly.contains("internal fun encodedSize(): Int = 4 + (this.raw).size"))
        assertTrue(blobOnly.contains("= this.raw.contentHashCode()"))

        val empty = out.files.getValue("org/example/bind/model/EmptyMarker.kt")
        assertFalse(empty.contains("data class EmptyMarker"))
        assertTrue(empty.contains("class EmptyMarker"))
        assertTrue(empty.contains("internal fun encodedSize(): Int = 0"))
    }

    @Test
    fun emitsSliceRecordsNestedSlicesAndByteArrayListEquality() {
        val leafRef = recRef("example.com/sl", "Leaf")
        val treeRef = recRef("example.com/sl", "Tree")
        val bytesSliceRef = sliceRef(prim(Primitive.BYTES))
        val intMatrixRef = sliceRef(sliceRef(prim(Primitive.INT32)))
        val module = Module.newBuilder()
            .setLibName("sl")
            .setKotlinPackage("org.example.bind")
            .setRuntimePackage("org.example.rt")
            .addPackages(
                Package.newBuilder()
                    .setGoName("sl")
                    .setGoImportPath("example.com/sl")
                    .setKotlinPackage("org.example.bind.sl")
                    .addRecords(
                        Record.newBuilder()
                            .setGoName("Leaf")
                            .addFields(field("Code", "code", prim(Primitive.UINT32)))
                            .addFields(field("Blobs", "blobs", bytesSliceRef)),
                    )
                    .addRecords(
                        Record.newBuilder()
                            .setGoName("Tree")
                            .addFields(field("Leaves", "leaves", sliceRef(leafRef)))
                            .addFields(field("Matrix", "matrix", intMatrixRef))
                            .addFields(field("Fixed", "fixed", sliceRef(prim(Primitive.INT32)))),
                    )
                    .addInterfaces(
                        Interface.newBuilder()
                            .setGoName("SliceCallback")
                            .setUsedKotlinToGo(true)
                            .addMethods(
                                fn("SyncEcho", "syncEcho", 3, ret = sliceRef(treeRef))
                                    .addParams(param("items", "items", sliceRef(treeRef))),
                            )
                            .addMethods(
                                fn("AsyncEcho", "asyncEcho", 4, async = true, ret = intMatrixRef)
                                    .setReturnsError(true)
                                    .addParams(param("rows", "rows", intMatrixRef)),
                            ),
                    )
                    .addFunctions(
                        fn("Echo", "echo", 1, ret = sliceRef(treeRef))
                            .addParams(param("items", "items", sliceRef(treeRef))),
                    )
                    .addFunctions(
                        fn("EchoAsync", "echoAsync", 2, async = true, ret = intMatrixRef)
                            .setReturnsError(true)
                            .addParams(param("rows", "rows", intMatrixRef)),
                    ),
            )
            .build()

        val out = KotlinPoetEmitter.emit(module)
        val leaf = out.files.getValue("org/example/bind/sl/Leaf.kt")
        assertTrue(leaf.contains("val blobs: List<ByteArray>"))
        assertTrue(leaf.contains("override fun equals(other: Any?): Boolean"))
        assertTrue(leaf.contains("override fun hashCode(): Int"))
        assertTrue(leaf.contains("contentEquals"))
        assertTrue(leaf.contains("contentHashCode"))

        val tree = out.files.getValue("org/example/bind/sl/Tree.kt")
        assertTrue(tree.contains("val leaves: List<Leaf>"))
        assertTrue(tree.contains("val matrix: List<List<Int>>"))
        assertTrue(tree.contains("(this.fixed).size * 4"))
        assertTrue(tree.contains("readSlice {"))

        val funcs = out.files.getValue("org/example/bind/sl/SlFunctions.kt")
        assertTrue(funcs.contains("fun echo(items: List<Tree>): List<Tree>"))
        assertTrue(funcs.contains("suspend fun echoAsync(rows: List<List<Int>>): List<List<Int>>"))

        val mod = out.files.getValue("org/example/bind/GobindModule.kt")
        assertFalse(mod.contains("{ __gobind_w -> {"))
        assertFalse(mod.contains("outFrame"))
        assertFalse(mod.contains("Pointer"))
        assertTrue(mod.contains("GoRuntime.launchCallbackRecord(cbId,"))
        assertTrue(mod.contains(", cancellable = false)"))
    }

    @Test
    fun emitsHandlesEmbeddedInterfacesGoProxyAndCallbacks() {
        val out = KotlinPoetEmitter.emit(buildHandlesAndInterfacesModule())
        assertTrue(out.proguard.contains("-keep class org.example.bind.GobindModule { *; }"))
        assertTrue(out.proguard.contains("-keep class org.example.bind.app.GobindNative { *; }"))
        assertTrue(out.proguard.contains("-keep class org.example.bind.base.GobindNative { *; }"))

        val session = out.files.getValue("org/example/bind/app/Session.kt")
        assertTrue(session.contains("class Session internal constructor("))
        assertTrue(session.contains("AutoCloseable"))
        assertTrue(session.contains("GoRuntime.registerHandle(this, handleRef)"))
        assertTrue(session.contains("Reference.reachabilityFence(this)"))
        assertTrue(session.contains("Reference.reachabilityFence(other)"))
        assertTrue(session.contains("GoRuntime.awaitGoCall<ChildGoProxy>("))
        assertTrue(
            session.contains(
                "decode = { __gobind_scalar, _ -> " +
                    "ChildGoProxy(GoRuntime.requireHandle(__gobind_scalar)) }",
            ),
        )
        assertTrue(session.contains("onCancelValue = { it.close() }"))
        assertTrue(session.contains("GobindNative.gobind_m3(__gobind_callId, __gobind_recv)"))

        val child = out.files.getValue("org/example/bind/app/Child.kt")
        assertTrue(child.contains("interface Child : Base"))
        assertTrue(child.contains("internal class ChildGoProxy internal constructor("))
        assertTrue(child.contains("override fun name(): String"))
        assertTrue(child.contains("override suspend fun ping(): String"))
        assertTrue(
            child.contains(
                "org.example.bind.base.GobindNative.gobind_m1(__gobind_callId, __gobind_recv)",
            ),
        )
        assertTrue(child.contains("GobindNative.gobind_m4(__gobind_recv, __gobind_frame.addr)"))
        assertFalse(child.contains("abstract fun"))

        val mod = out.files.getValue("org/example/bind/GobindModule.kt")
        assertTrue(mod.contains("GoRuntime.load(\"demo\", this)"))
        assertFalse(mod.contains("outFrame"))
        assertFalse(mod.contains("Pointer"))
        assertTrue(mod.contains("5 ->"))
        assertTrue(mod.contains("GoRuntime.getKotlinHandle(handle, Host::class.java)"))
        assertTrue(mod.contains("GoRuntime.launchCallbackScalar(cbId, cancellable = false)"))
        assertTrue(mod.contains("GoRuntime.cloneHandle(__gobind_res.borrowHandle())"))
        assertTrue(mod.contains("Reference.reachabilityFence(__gobind_res)"))
        assertTrue(mod.contains("6 ->"))
        assertTrue(mod.contains("val __gobind_p0 = ChildGoProxy(GoRuntime.requireHandle(arg0))"))
        assertTrue(mod.contains("GoRuntime.launchCallbackScalar(cbId)"))

        val funcs = out.files.getValue("org/example/bind/app/AppFunctions.kt")
        assertTrue(funcs.contains("suspend fun start(h: Host): Session"))
        assertTrue(
            funcs.contains(
                "GobindNative.gobind_m7(__gobind_callId, GoRuntime.insertKotlinHandle(h))",
            ),
        )
        assertTrue(funcs.contains("onCancelValue = { it.close() }"))
    }

    @Test
    fun emitsCallbackFastPathsAndAllLaunchCallbackKinds() {
        val mod = KotlinPoetEmitter.emit(buildCallbackKindsModule())
            .files
            .getValue("org/example/bind/GobindModule.kt")
        assertFalse(mod.contains("@Suppress(\"UNUSED_PARAMETER\")"))
        assertFalse(mod.contains("outFrame"))
        assertFalse(mod.contains("Pointer"))
        assertTrue(mod.contains("val __gobind_p0 = arg0.toInt()"))
        assertTrue(mod.contains("GoRuntime.launchCallbackString(cbId, cancellable = false)"))
        assertTrue(mod.contains("val __gobind_p0 = GoCallFrame.readUtf8(argsBuf)"))
        assertTrue(mod.contains("GoRuntime.launchCallbackBytes(cbId, cancellable = false)"))
        assertTrue(mod.contains("val __gobind_p0 = GoCallFrame.readRawBytes(argsBuf)"))
        assertTrue(
            mod.contains(
                "GoRuntime.launchCallbackRecord(cbId, { it.encodedSize() }, " +
                    "{ v, w -> v.encodeTo(w) }, cancellable = false)",
            ),
        )
        assertTrue(mod.contains("val __gobind_p0 = arg0 != 0L"))
        assertTrue(mod.contains("GoRuntime.launchCallbackUnit(cbId)"))
        assertTrue(mod.contains("GoRuntime.launchCallbackString(cbId)"))
        assertTrue(mod.contains("val __gobind_reader = GoBufferReader(argsBuf)"))
        assertTrue(mod.contains("GoRuntime.launchCallbackBytes(cbId)"))
        assertTrue(
            mod.contains(
                "GoRuntime.launchCallbackRecord(cbId, { it.encodedSize() }, " +
                    "{ v, w -> v.encodeTo(w) })",
            ),
        )
    }

    @Test
    fun emitsZeroLeakIfaceOrderAndAsyncWireInputInsideStart() {
        val boxRef = handleRef("example.com/o", "Box")
        val hostRef = ifaceRef("example.com/o", "Host")
        val itemRef = recRef("example.com/o", "Item")
        val module = Module.newBuilder()
            .setLibName("ord")
            .setKotlinPackage("org.example.bind")
            .setRuntimePackage("org.example.rt")
            .addPackages(
                Package.newBuilder()
                    .setGoName("ord")
                    .setGoImportPath("example.com/o")
                    .setKotlinPackage("org.example.bind.ord")
                    .addHandles(Handle.newBuilder().setGoName("Box"))
                    .addInterfaces(
                        Interface.newBuilder().setGoName("Host").setUsedKotlinToGo(true),
                    )
                    .addRecords(
                        Record.newBuilder()
                            .setGoName("Item")
                            .addFields(field("Tag", "tag", prim(Primitive.STRING))),
                    )
                    .addFunctions(
                        fn("SyncRun", "syncRun", 1, ret = itemRef)
                            .addParams(param("box", "box", boxRef))
                            .addParams(param("host", "host", hostRef))
                            .addParams(param("tag", "tag", prim(Primitive.STRING))),
                    )
                    .addFunctions(
                        fn("AsyncRun", "asyncRun", 2, async = true, ret = itemRef)
                            .addParams(param("box", "box", boxRef))
                            .addParams(param("host", "host", hostRef))
                            .addParams(param("item", "item", itemRef)),
                    ),
            )
            .build()

        val funcs = KotlinPoetEmitter.emit(module).files
            .getValue("org/example/bind/ord/OrdFunctions.kt")
        val syncBody = funcs.substringBefore("public suspend fun asyncRun")
        val ensureIdx = syncBody.indexOf("GobindNative.ensureLoaded()")
        val borrowIdx = syncBody.indexOf("box.borrowHandle()")
        val acquireIdx = syncBody.indexOf("GoCallFrame.acquire()")
        val writeIdx = syncBody.indexOf("__gobind_w.writeString(tag)")
        val insertIdx = syncBody.indexOf("GoRuntime.insertKotlinHandle(host)")
        val decodeIdx = syncBody.indexOf(
            "GoRuntime.takeSyncRecord(__gobind_status, __gobind_frame)",
        )
        val releaseIdx = syncBody.indexOf("__gobind_frame.release()")
        assertTrue(ensureIdx in 0 until borrowIdx)
        assertTrue(borrowIdx < acquireIdx)
        assertTrue(acquireIdx < writeIdx)
        assertTrue(writeIdx < insertIdx)
        assertTrue(insertIdx < decodeIdx)
        assertTrue(decodeIdx < releaseIdx)

        val asyncBody = funcs.substringAfter("public suspend fun asyncRun")
        val startIdx = asyncBody.indexOf("start = { __gobind_callId ->")
        val asyncBorrowIdx = asyncBody.indexOf("box.borrowHandle()")
        val withWireIdx = asyncBody.indexOf("GoCallFrame.withWireInput(")
        val encodeIdx = asyncBody.indexOf("(item).encodeTo(__gobind_w)")
        val asyncInsertIdx = asyncBody.indexOf("GoRuntime.insertKotlinHandle(host)")
        assertTrue(startIdx in 0 until asyncBorrowIdx)
        assertTrue(asyncBorrowIdx < withWireIdx)
        assertTrue(withWireIdx < encodeIdx)
        assertTrue(encodeIdx < asyncInsertIdx)
        assertTrue(
            asyncBody.contains(
                "decode = { _, __gobind_buf -> Item.decodeFrom(GoBufferReader(__gobind_buf)) }",
            ),
        )
    }

    @Test
    fun omitsGobindNativeForCallbackOnlyPackage() {
        val module = Module.newBuilder()
            .setLibName("cb")
            .setKotlinPackage("org.example.bind")
            .setRuntimePackage("org.example.rt")
            .addPackages(
                Package.newBuilder()
                    .setGoName("cb")
                    .setGoImportPath("example.com/cb")
                    .setKotlinPackage("org.example.bind.cb")
                    .addInterfaces(
                        Interface.newBuilder()
                            .setGoName("Listener")
                            .setUsedKotlinToGo(true)
                            .addMethods(
                                fn("OnEvent", "onEvent", 1)
                                    .addParams(param("code", "code", prim(Primitive.INT32))),
                            ),
                    ),
            )
            .build()

        val out = KotlinPoetEmitter.emit(module)
        assertFalse(out.files.containsKey("org/example/bind/cb/GobindNative.kt"))
        assertFalse(out.proguard.contains("GobindNative"))
        val mod = out.files.getValue("org/example/bind/GobindModule.kt")
        assertTrue(mod.contains("@Suppress(\"UNUSED_PARAMETER\")"))
        assertFalse(mod.contains("outFrame"))
        assertTrue(mod.contains("1 ->"))
        assertTrue(mod.contains("val __gobind_p0 = arg0.toInt()"))
        assertTrue(mod.contains("GoRuntime.launchCallbackUnit(cbId, cancellable = false)"))
        assertTrue(
            mod.contains("throw GoException(\"Unknown async callback methodId: \$methodId\")"),
        )
    }

    @Test
    fun producesBitForBitDeterministicSrcjar() {
        val module = Module.newBuilder()
            .setLibName("det")
            .setKotlinPackage("org.example.det")
            .setRuntimePackage("org.example.rt")
            .addPackages(
                Package.newBuilder()
                    .setGoName("api")
                    .setGoImportPath("example.com/api")
                    .setKotlinPackage("org.example.det.api")
                    .addFunctions(fn("Ping", "ping", 1)),
            )
            .build()
        val dir = Files.createTempDirectory("gobind-codegen-test")
        try {
            val out1 = dir.resolve("b1.srcjar")
            val out2 = dir.resolve("b2.srcjar")
            val emitted = KotlinPoetEmitter.emit(module)
            KotlinEmitterHelpers.writeDeterministicSrcjar(emitted.files, out1)
            KotlinEmitterHelpers.writeDeterministicSrcjar(emitted.files, out2)

            assertArrayEquals(Files.readAllBytes(out1), Files.readAllBytes(out2))
            ZipFile(out1.toFile()).use { zf ->
                val names = zf.entries().toList().map { it.name }
                assertEquals(
                    listOf(
                        "org/example/det/GobindModule.kt",
                        "org/example/det/api/ApiFunctions.kt",
                        "org/example/det/api/GobindNative.kt",
                    ),
                    names,
                )
            }
        } finally {
            dir.toFile().deleteRecursively()
        }
    }
}

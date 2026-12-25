package buildtools.gobind.codegen

import buildtools.gobind.ir.Field
import buildtools.gobind.ir.Function
import buildtools.gobind.ir.Handle
import buildtools.gobind.ir.Interface
import buildtools.gobind.ir.Module
import buildtools.gobind.ir.Package
import buildtools.gobind.ir.Param
import buildtools.gobind.ir.Primitive
import buildtools.gobind.ir.Record
import buildtools.gobind.ir.TypeName
import buildtools.gobind.ir.TypeRef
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
        assertTrue(mod.contains("GoRuntime.writeOutRecord(outFrame,"))
        assertTrue(mod.contains("GoRuntime.launchCallbackRecord(cbId,"))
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
        assertTrue(mod.contains("5 ->"))
        assertTrue(mod.contains("GoRuntime.getKotlinHandle(handle, Host::class.java)"))
        assertTrue(
            mod.contains(
                "GoRuntime.writeOutScalar(" +
                    "outFrame, GoRuntime.cloneHandle(__gobind_res.borrowHandle()))",
            ),
        )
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
        assertTrue(mod.contains("val __gobind_p0 = arg0.toInt()"))
        assertTrue(
            mod.contains("GoRuntime.writeOutString(outFrame, GoRuntime.STATUS_OK, __gobind_res)"),
        )
        assertTrue(mod.contains("val __gobind_p0 = GoCallFrame.readUtf8(argsBuf)"))
        assertTrue(
            mod.contains("GoRuntime.writeOutBytes(outFrame, GoRuntime.STATUS_OK, __gobind_res)"),
        )
        assertTrue(mod.contains("val __gobind_p0 = GoCallFrame.readRawBytes(argsBuf)"))
        assertTrue(
            mod.contains(
                "GoRuntime.writeOutRecord(outFrame, __gobind_res.encodedSize()) " +
                    "{ __gobind_res.encodeTo(it) }",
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

    private fun buildCallbackKindsModule(): Module {
        val itemRef = recRef("example.com/cb", "Item")
        return Module.newBuilder()
            .setLibName("cb")
            .setKotlinPackage("org.example.bind")
            .setRuntimePackage("org.example.rt")
            .addPackages(
                Package.newBuilder()
                    .setGoName("cb")
                    .setGoImportPath("example.com/cb")
                    .setKotlinPackage("org.example.bind.cb")
                    .addRecords(
                        Record.newBuilder()
                            .setGoName("Item")
                            .addFields(field("Tag", "tag", prim(Primitive.STRING))),
                    )
                    .addInterfaces(
                        Interface.newBuilder()
                            .setGoName("Host")
                            .setUsedKotlinToGo(true)
                            .addMethods(
                                fn("SyncScalar", "syncScalar", 1, ret = prim(Primitive.STRING))
                                    .addParams(param("n", "n", prim(Primitive.INT32))),
                            )
                            .addMethods(
                                fn("SyncString", "syncString", 2, ret = prim(Primitive.BYTES))
                                    .addParams(param("s", "s", prim(Primitive.STRING))),
                            )
                            .addMethods(
                                fn("SyncBytes", "syncBytes", 3, ret = itemRef)
                                    .addParams(param("b", "b", prim(Primitive.BYTES))),
                            )
                            .addMethods(
                                fn("AsyncUnit", "asyncUnit", 4, async = true)
                                    .addParams(param("flag", "flag", prim(Primitive.BOOL))),
                            )
                            .addMethods(
                                fn(
                                    "AsyncString",
                                    "asyncString",
                                    5,
                                    async = true,
                                    ret = prim(Primitive.STRING),
                                )
                                    .addParams(param("s", "s", prim(Primitive.STRING))),
                            )
                            .addMethods(
                                fn(
                                    "AsyncBytes",
                                    "asyncBytes",
                                    6,
                                    async = true,
                                    ret = prim(Primitive.BYTES),
                                )
                                    .addParams(param("a", "a", prim(Primitive.INT32)))
                                    .addParams(param("b", "b", prim(Primitive.STRING))),
                            )
                            .addMethods(
                                fn("AsyncRecord", "asyncRecord", 7, async = true, ret = itemRef)
                                    .addParams(param("item", "item", itemRef)),
                            ),
                    ),
            )
            .build()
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
        assertTrue(mod.contains("1 ->"))
        assertTrue(mod.contains("val __gobind_p0 = arg0.toInt()"))
        assertTrue(mod.contains("GoRuntime.writeOutScalar(outFrame, 0L)"))
        assertTrue(mod.contains("Unknown async callback methodId"))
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

    private fun buildHandlesAndInterfacesModule(): Module {
        val baseName = typeName("example.com/base", "Base")
        val childRef = ifaceRef("example.com/app", "Child")
        val hostRef = ifaceRef("example.com/app", "Host")
        val sessRef = handleRef("example.com/app", "Session")
        return Module.newBuilder()
            .setLibName("demo")
            .setKotlinPackage("org.example.bind")
            .setRuntimePackage("org.example.rt")
            .addPackages(
                Package.newBuilder()
                    .setGoName("base")
                    .setGoImportPath("example.com/base")
                    .setKotlinPackage("org.example.bind.base")
                    .addInterfaces(
                        Interface.newBuilder()
                            .setGoName("Base")
                            .setUsedGoToKotlin(true)
                            .addMethods(
                                fn("Ping", "ping", 1, async = true, ret = prim(Primitive.STRING))
                                    .setReturnsError(true),
                            ),
                    ),
            )
            .addPackages(
                Package.newBuilder()
                    .setGoName("app")
                    .setGoImportPath("example.com/app")
                    .setKotlinPackage("org.example.bind.app")
                    .addHandles(
                        Handle.newBuilder()
                            .setGoName("Session")
                            .addMethods(
                                fn("Send", "send", 2, ret = prim(Primitive.STRING))
                                    .addParams(param("other", "other", sessRef)),
                            )
                            .addMethods(
                                fn("OpenChild", "openChild", 3, async = true, ret = childRef)
                                    .setReturnsError(true),
                            ),
                    )
                    .addInterfaces(
                        Interface.newBuilder()
                            .setGoName("Child")
                            .setUsedGoToKotlin(true)
                            .addEmbedded(baseName)
                            .addMethods(fn("Name", "name", 4, ret = prim(Primitive.STRING))),
                    )
                    .addInterfaces(
                        Interface.newBuilder()
                            .setGoName("Host")
                            .setUsedKotlinToGo(true)
                            .addMethods(fn("GetSession", "getSession", 5, ret = sessRef))
                            .addMethods(
                                fn("Attach", "attach", 6, async = true, ret = sessRef)
                                    .setReturnsError(true)
                                    .addParams(param("c", "c", childRef)),
                            ),
                    )
                    .addFunctions(
                        fn("Start", "start", 7, async = true, ret = sessRef)
                            .setReturnsError(true)
                            .addParams(param("h", "h", hostRef)),
                    ),
            )
            .build()
    }

    private fun fn(
        go: String,
        kt: String,
        id: Int,
        async: Boolean = false,
        ret: TypeRef? = null,
    ): Function.Builder = Function.newBuilder()
        .setGoName(go)
        .setKotlinName(kt)
        .setMethodId(id)
        .setHasContext(async)
        .apply { if (ret != null) setReturnType(ret) }

    private fun typeName(pkg: String, name: String): TypeName =
        TypeName.newBuilder().setGoImportPath(pkg).setGoName(name).build()

    private fun handleRef(pkg: String, name: String): TypeRef =
        TypeRef.newBuilder().setHandle(typeName(pkg, name)).build()

    private fun ifaceRef(pkg: String, name: String): TypeRef =
        TypeRef.newBuilder().setIface(typeName(pkg, name)).build()

    private fun recRef(pkg: String, name: String): TypeRef =
        TypeRef.newBuilder().setRecord(typeName(pkg, name)).build()

    private fun prim(p: Primitive): TypeRef = TypeRef.newBuilder().setPrimitive(p).build()

    private fun sliceRef(elem: TypeRef): TypeRef = TypeRef.newBuilder().setSlice(elem).build()

    private fun param(go: String, kt: String, ref: TypeRef, direct: Boolean = false): Param =
        Param.newBuilder()
            .setGoName(go)
            .setKotlinName(kt)
            .setType(ref)
            .setDirectBuffer(direct)
            .build()

    private fun field(go: String, kt: String, ref: TypeRef): Field = Field.newBuilder()
        .setGoName(go)
        .setKotlinName(kt)
        .setType(ref)
        .build()
}

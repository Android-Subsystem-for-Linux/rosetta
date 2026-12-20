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
import buildtools.gobind.testrt.GoBufferReader
import buildtools.gobind.testrt.GoBufferWriter
import buildtools.gobind.testrt.GoException
import buildtools.gobind.testrt.GoRuntime
import java.nio.ByteBuffer
import java.nio.file.Files
import java.util.zip.ZipFile
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class KotlinPoetEmitterTest {
    @Test
    fun emitsRuntimeDefaultJdkCleanerAndWireCodec() {
        val out = RuntimeEmitter.emit("org.example.rt")
        assertEquals(
            setOf(
                "org/example/rt/GoBuffer.kt",
                "org/example/rt/GoException.kt",
                "org/example/rt/GoRuntime.kt",
            ),
            out.files.keys,
        )
        assertEquals("-keep class org.example.rt.** { *; }\n", out.proguard)

        val ex = out.files.getValue("org/example/rt/GoException.kt")
        assertTrue(ex.contains("class GoException("))
        assertTrue(ex.contains("RuntimeException(message)"))

        val buf = out.files.getValue("org/example/rt/GoBuffer.kt")
        assertTrue(buf.contains("class GoBufferWriter"))
        assertTrue(buf.contains("class GoBufferReader"))
        assertTrue(buf.contains("fun writeBool(v: Boolean)"))
        assertTrue(buf.contains("fun writeFloat32(v: Float)"))
        assertTrue(buf.contains("fun writeFloat64(v: Double)"))
        assertTrue(buf.contains("fun writeString(v: String)"))
        assertTrue(buf.contains("fun writeBytes(v: ByteArray)"))
        assertTrue(buf.contains("fun readBool(): Boolean"))
        assertTrue(buf.contains("fun readInt32(): Int"))
        assertTrue(buf.contains("fun readInt64(): Long"))
        assertTrue(buf.contains("fun readFloat32(): Float"))
        assertTrue(buf.contains("fun readFloat64(): Double"))
        assertTrue(buf.contains("fun readString(): String"))
        assertTrue(buf.contains("fun readBytes(): ByteArray"))
        assertTrue(buf.contains("truncated gobind buffer"))

        val rt = out.files.getValue("org/example/rt/GoRuntime.kt")
        assertTrue(rt.contains("const val STATUS_OK: Int = 0"))
        assertTrue(rt.contains("const val STATUS_ERROR: Int = 1"))
        assertTrue(rt.contains("const val STATUS_CANCELED: Int = 2"))
        assertTrue(rt.contains("external fun gobind_init_callbacks("))
        assertTrue(rt.contains("external fun gobind_free(ptr: Pointer)"))
        assertTrue(rt.contains("external fun gobind_alloc(size: Int): Pointer?"))
        assertTrue(rt.contains("external fun gobind_release_handle(handle: Long)"))
        assertTrue(rt.contains("external fun gobind_clone_handle(handle: Long): Long"))
        assertTrue(rt.contains("external fun gobind_cancel_go_call(callId: Long)"))
        assertTrue(rt.contains("external fun gobind_complete_kotlin_call("))
        assertTrue(rt.contains("CallbackThreadInitializer(true, false, \"gobind-cb\")"))
        assertTrue(rt.contains("Cleaner.create()"))
        assertTrue(rt.contains("cleaner.register(target, action)"))
        assertTrue(rt.contains("cls.cast(obj)"))
        assertTrue(rt.contains("CoroutineStart.UNDISPATCHED"))
        assertTrue(rt.contains("cont.resume(value) { _, leaked, _ -> cancelHandler(leaked) }"))
        assertFalse(rt.contains("Memory.close"))
        assertFalse(rt.contains("GlobalScope"))
        assertFalse(rt.contains("kotlin.concurrent.thread"))
        assertFalse(rt.contains("UNCHECKED_CAST"))
        assertFalse(rt.contains("abstract fun"))
    }

    @Test
    fun emitsRuntimeWithCustomCleanerClass() {
        val out = RuntimeEmitter.emit("org.example.rt", "org.example.android.SystemCleaner")
        val rt = out.files.getValue("org/example/rt/GoRuntime.kt")
        assertTrue(rt.contains("import org.example.android.SystemCleaner"))
        assertTrue(rt.contains("SystemCleaner.register(target, action)"))
        assertFalse(rt.contains("Cleaner.create()"))
        assertFalse(rt.contains("import java.lang.ref.Cleaner"))
    }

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
                        Function.newBuilder()
                            .setGoName("ReadInto")
                            .setKotlinName("readInto")
                            .setDoc("Reads 100% of bytes */ safely.")
                            .setMethodId(1)
                            .addParams(param("flag", "flag", prim(Primitive.BOOL)))
                            .addParams(param("tag", "tag", prim(Primitive.STRING)))
                            .addParams(param("buf", "buf", prim(Primitive.BYTES), direct = true))
                            .addParams(param("off", "off", prim(Primitive.UINT64)))
                            .addParams(param("extra", "extra", prim(Primitive.BYTES)))
                            .setReturnType(prim(Primitive.UINT32)),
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
        assertTrue(
            native.contains(
                "p0: Byte,\n" +
                    "        p2Ptr: Pointer?,\n" +
                    "        p2Len: Int,\n" +
                    "        p3: Long,\n" +
                    "        args: ByteArray?,\n" +
                    "        argsLen: Int,\n" +
                    "        out3: LongArray,",
            ),
        )
        assertFalse(native.contains("fun ensureLoaded"))

        val funcs = out.files.getValue("org/example/bind/io/IoFunctions.kt")
        assertTrue(funcs.contains("buf: ByteBuffer"))
        assertTrue(funcs.contains("off: ULong"))
        assertTrue(funcs.contains("): UInt"))
        assertTrue(funcs.contains("GoRuntime.directBufferPointer(buf, \"buf\")"))
        assertTrue(funcs.contains("__gobind_writer.writeString(tag)"))
        assertTrue(funcs.contains("__gobind_writer.writeBytes(extra)"))
        assertTrue(funcs.contains("Reference.reachabilityFence(buf)"))
        assertTrue(funcs.contains("if (flag) 1.toByte() else 0.toByte()"))
        assertTrue(funcs.contains("off.toLong()"))
        assertTrue(funcs.contains("return __gobind_out3[1].toInt().toUInt()"))
        assertTrue(funcs.contains("Reads 100% of bytes * / safely."))
    }

    @Test
    fun emitsRecordByteArrayEqualsHashCodeAndEmptyRecord() {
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
                    .addRecords(
                        Record.newBuilder()
                            .setGoName("EmptyMarker"),
                    ),
            )
            .build()

        val out = KotlinPoetEmitter.emit(module)
        // Package has only records -> no GobindNative.kt emitted!
        assertFalse(out.files.containsKey("org/example/bind/model/GobindNative.kt"))
        assertEquals("-keep class org.example.bind.GobindModule { *; }\n", out.proguard)

        val packet = out.files.getValue("org/example/bind/model/Packet.kt")
        assertTrue(packet.contains("data class Packet("))
        assertTrue(packet.contains("val id: UInt"))
        assertTrue(packet.contains("val payload: ByteArray"))
        assertTrue(packet.contains("val flags: ULong"))
        assertTrue(packet.contains("writer.writeInt32((this.id).toInt())"))
        assertTrue(packet.contains("writer.writeBytes(this.payload)"))
        assertTrue(packet.contains("writer.writeInt64((this.flags).toLong())"))
        assertTrue(packet.contains("id = reader.readInt32().toUInt()"))
        assertTrue(packet.contains("payload = reader.readBytes()"))
        assertTrue(packet.contains("flags = reader.readInt64().toULong()"))
        assertTrue(packet.contains("this.payload.contentEquals(other.payload)"))
        assertTrue(packet.contains("this.payload.contentHashCode()"))

        val blobOnly = out.files.getValue("org/example/bind/model/BlobOnly.kt")
        assertTrue(blobOnly.contains("= this.raw.contentHashCode()"))
        assertFalse(blobOnly.contains("var __gobind_hash"))

        val empty = out.files.getValue("org/example/bind/model/EmptyMarker.kt")
        assertFalse(empty.contains("data class EmptyMarker"))
        assertTrue(empty.contains("class EmptyMarker"))
    }

    @Test
    fun emitsHandlesEmbeddedInterfacesGoProxyAndCallbacks() {
        val baseRef =
            TypeName.newBuilder().setGoImportPath("example.com/base").setGoName("Base").build()
        val childRef =
            TypeName.newBuilder().setGoImportPath("example.com/app").setGoName("Child").build()
        val hostRef =
            TypeName.newBuilder().setGoImportPath("example.com/app").setGoName("Host").build()
        val sessRef =
            TypeName.newBuilder().setGoImportPath("example.com/app").setGoName("Session").build()

        val module = Module.newBuilder()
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
                                Function.newBuilder()
                                    .setGoName("Ping")
                                    .setKotlinName("ping")
                                    .setHasContext(true)
                                    .setReturnsError(true)
                                    .setMethodId(1)
                                    .setReturnType(prim(Primitive.STRING)),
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
                                Function.newBuilder()
                                    .setGoName("Send")
                                    .setKotlinName("send")
                                    .setMethodId(2)
                                    .addParams(
                                        param(
                                            "other",
                                            "other",
                                            TypeRef.newBuilder().setHandle(sessRef).build(),
                                        ),
                                    )
                                    .setReturnType(prim(Primitive.STRING)),
                            )
                            .addMethods(
                                Function.newBuilder()
                                    .setGoName("OpenChild")
                                    .setKotlinName("openChild")
                                    .setHasContext(true)
                                    .setReturnsError(true)
                                    .setMethodId(3)
                                    .setReturnType(TypeRef.newBuilder().setIface(childRef).build()),
                            ),
                    )
                    .addInterfaces(
                        Interface.newBuilder()
                            .setGoName("Child")
                            .setUsedGoToKotlin(true)
                            .addEmbedded(baseRef)
                            .addMethods(
                                Function.newBuilder()
                                    .setGoName("Name")
                                    .setKotlinName("name")
                                    .setMethodId(4)
                                    .setReturnType(prim(Primitive.STRING)),
                            ),
                    )
                    .addInterfaces(
                        Interface.newBuilder()
                            .setGoName("Host")
                            .setUsedKotlinToGo(true)
                            .addMethods(
                                Function.newBuilder()
                                    .setGoName("GetSession")
                                    .setKotlinName("getSession")
                                    .setMethodId(5)
                                    .setReturnType(TypeRef.newBuilder().setHandle(sessRef).build()),
                            )
                            .addMethods(
                                Function.newBuilder()
                                    .setGoName("Attach")
                                    .setKotlinName("attach")
                                    .setHasContext(true)
                                    .setReturnsError(true)
                                    .setMethodId(6)
                                    .addParams(
                                        param(
                                            "c",
                                            "c",
                                            TypeRef.newBuilder().setIface(childRef).build(),
                                        ),
                                    )
                                    .setReturnType(TypeRef.newBuilder().setHandle(sessRef).build()),
                            ),
                    )
                    .addFunctions(
                        Function.newBuilder()
                            .setGoName("Start")
                            .setKotlinName("start")
                            .setHasContext(true)
                            .setReturnsError(true)
                            .setMethodId(7)
                            .addParams(
                                param("h", "h", TypeRef.newBuilder().setIface(hostRef).build()),
                            )
                            .setReturnType(TypeRef.newBuilder().setHandle(sessRef).build()),
                    ),
            )
            .build()

        val out = KotlinPoetEmitter.emit(module)
        assertTrue(out.proguard.contains("-keep class org.example.bind.GobindModule { *; }"))
        assertTrue(out.proguard.contains("-keep class org.example.bind.app.GobindNative { *; }"))
        assertTrue(out.proguard.contains("-keep class org.example.bind.base.GobindNative { *; }"))

        val session = out.files.getValue("org/example/bind/app/Session.kt")
        assertTrue(session.contains("class Session internal constructor("))
        assertTrue(session.contains("AutoCloseable"))
        assertTrue(session.contains("GoRuntime.registerHandle(this, handleRef)"))
        assertTrue(session.contains("Reference.reachabilityFence(this)"))
        assertTrue(session.contains("Reference.reachabilityFence(other)"))
        assertTrue(
            session.contains(
                "return GoRuntime.takeSyncBytes(__gobind_out3).toString(Charsets.UTF_8)",
            ),
        )
        assertTrue(session.contains("GobindNative.ensureLoaded()"))
        assertTrue(session.contains("GoRuntime.awaitGoCall<ChildGoProxy>("))
        assertTrue(session.contains("onCancelValue = { it.close() }"))
        assertTrue(session.contains("ChildGoProxy(GoRuntime.requireHandle("))

        val child = out.files.getValue("org/example/bind/app/Child.kt")
        assertTrue(child.contains("interface Child : Base"))
        assertTrue(child.contains("internal class ChildGoProxy internal constructor("))
        assertTrue(child.contains("override fun name(): String"))
        assertTrue(child.contains("override suspend fun ping(): String"))
        assertTrue(
            child.contains(
                "org.example.bind.base.GobindNative.gobind_m1(" +
                    "__gobind_callId, __gobind_recv, __gobind_out3)",
            ),
        )
        assertTrue(child.contains("GobindNative.gobind_m4(__gobind_recv, __gobind_out3)"))
        assertFalse(child.contains("abstract fun"))

        val mod = out.files.getValue("org/example/bind/GobindModule.kt")
        assertTrue(mod.contains("GoRuntime.load(\"demo\", this)"))
        assertTrue(mod.contains("5 ->"))
        assertTrue(mod.contains("GoRuntime.getKotlinHandle(handle, Host::class.java)"))
        assertTrue(mod.contains("GoRuntime.cloneHandle(__gobind_res.borrowHandle())"))
        assertTrue(mod.contains("Reference.reachabilityFence(__gobind_res)"))
        assertTrue(mod.contains("6 ->"))
        assertTrue(
            mod.contains("ChildGoProxy(GoRuntime.requireHandle(__gobind_reader.readInt64()))"),
        )
        assertTrue(mod.contains("GoRuntime.launchCallback(cbId)"))

        val funcs = out.files.getValue("org/example/bind/app/AppFunctions.kt")
        assertTrue(funcs.contains("suspend fun start(h: Host): Session"))
        assertTrue(funcs.contains("GoRuntime.insertKotlinHandle(h)"))
        assertTrue(funcs.contains("onCancelValue = { it.close() }"))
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
                                Function.newBuilder()
                                    .setGoName("OnEvent")
                                    .setKotlinName("onEvent")
                                    .setMethodId(1)
                                    .addParams(param("code", "code", prim(Primitive.INT32))),
                            ),
                    ),
            )
            .build()

        val out = KotlinPoetEmitter.emit(module)
        assertFalse(out.files.containsKey("org/example/bind/cb/GobindNative.kt"))
        assertFalse(out.proguard.contains("GobindNative"))
        val mod = out.files.getValue("org/example/bind/GobindModule.kt")
        assertTrue(mod.contains("1 ->"))
        assertTrue(mod.contains("GoRuntime.writeOutScalar(out3, 0L)"))
        assertTrue(mod.contains("Unknown async callback methodId"))
    }

    @Test
    fun producesBitForBitDeterministicSrcjar() {
        val dir = Files.createTempDirectory("gobind-codegen-test")
        try {
            val out1 = dir.resolve("rt1.srcjar")
            val out2 = dir.resolve("rt2.srcjar")
            val emitted = RuntimeEmitter.emit("org.example.rt")
            KotlinEmitterHelpers.writeDeterministicSrcjar(emitted.files, out1)
            KotlinEmitterHelpers.writeDeterministicSrcjar(emitted.files, out2)

            val bytes1 = Files.readAllBytes(out1)
            val bytes2 = Files.readAllBytes(out2)
            assertArrayEquals(bytes1, bytes2)

            ZipFile(out1.toFile()).use { zf ->
                val names = zf.entries().toList().map { it.name }
                assertEquals(
                    listOf(
                        "org/example/rt/GoBuffer.kt",
                        "org/example/rt/GoException.kt",
                        "org/example/rt/GoRuntime.kt",
                    ),
                    names,
                )
            }
        } finally {
            dir.toFile().deleteRecursively()
        }
    }

    @Test
    fun compiledGoBufferAndRuntimeBehavior() {
        val writer = GoBufferWriter()
        writer.writeBool(true)
        writer.writeBool(false)
        writer.writeInt32(-0x1234567)
        writer.writeInt64(0x0102030405060708L)
        writer.writeFloat32(3.5f)
        writer.writeFloat64(-123.75)
        writer.writeString("hello\u0000🚀")
        writer.writeString("")
        writer.writeBytes(byteArrayOf(1, 2, 3))
        writer.writeBytes(ByteArray(0))

        val reader = GoBufferReader(writer.toByteArray())
        assertTrue(reader.readBool())
        assertFalse(reader.readBool())
        assertEquals(-0x1234567, reader.readInt32())
        assertEquals(0x0102030405060708L, reader.readInt64())
        assertEquals(3.5f, reader.readFloat32(), 0.0f)
        assertEquals(-123.75, reader.readFloat64(), 0.0)
        assertEquals("hello\u0000🚀", reader.readString())
        assertEquals("", reader.readString())
        assertArrayEquals(byteArrayOf(1, 2, 3), reader.readBytes())
        assertArrayEquals(ByteArray(0), reader.readBytes())
        assertThrows(GoException::class.java) { reader.readBool() }

        assertThrows(IllegalStateException::class.java) { GoRuntime.requireLoaded() }
        assertNull(GoRuntime.loadedLibraryName())

        val id = GoRuntime.insertKotlinHandle("payload")
        assertEquals("payload", GoRuntime.getKotlinHandle(id, String::class.java))
        assertThrows(GoException::class.java) {
            GoRuntime.getKotlinHandle(id, StringBuilder::class.java)
        }
        assertThrows(GoException::class.java) {
            GoRuntime.getKotlinHandle(999_999L, String::class.java)
        }

        val emptyDirect = ByteBuffer.allocateDirect(0)
        val (emptyPtr, emptyLen) = GoRuntime.directBufferPointer(emptyDirect, "empty")
        assertNull(emptyPtr)
        assertEquals(0, emptyLen)

        val direct = ByteBuffer.allocateDirect(16)
        direct.position(4)
        direct.limit(10)
        val (ptr, len) = GoRuntime.directBufferPointer(direct, "buf")
        assertNotNull(ptr)
        assertEquals(6, len)

        assertThrows(IllegalArgumentException::class.java) {
            GoRuntime.directBufferPointer(ByteBuffer.allocate(8), "heap")
        }
        assertThrows(IllegalArgumentException::class.java) {
            GoRuntime.directBufferPointer(direct.asReadOnlyBuffer(), "ro")
        }
    }

    private fun prim(p: Primitive): TypeRef = TypeRef.newBuilder().setPrimitive(p).build()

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

package com.github.asl.binder.ksp

import com.tschuchort.compiletesting.JvmCompilationResult
import com.tschuchort.compiletesting.KotlinCompilation
import com.tschuchort.compiletesting.SourceFile
import com.tschuchort.compiletesting.configureKsp
import com.tschuchort.compiletesting.kspSourcesDir
import java.io.File
import org.jetbrains.kotlin.compiler.plugin.ExperimentalCompilerApi
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCompilerApi::class)
class BinderServiceProcessorTest {
    private val androidStubs = SourceFile.kotlin(
        "AndroidStubs.kt",
        """
        package android.os
        import java.io.Closeable
        import java.io.FileDescriptor
        interface IBinder {
            companion object { const val FIRST_CALL_TRANSACTION: Int = 1 }
        }
        open class Binder(descriptor: String = "") : IBinder {
            open fun onTransact(
                code: Int,
                data: Parcel,
                reply: Parcel?,
                flags: Int,
            ): Boolean = false
        }
        class Parcel {
            fun enforceInterface(descriptor: String) {}
            fun writeInterfaceToken(descriptor: String) {}
            fun writeInt(value: Int) {}
            fun readInt(): Int = 0
            fun writeLong(value: Long) {}
            fun readLong(): Long = 0L
            fun writeByte(value: Byte) {}
            fun readByte(): Byte = 0
            fun writeFloat(value: Float) {}
            fun readFloat(): Float = 0f
            fun writeDouble(value: Double) {}
            fun readDouble(): Double = 0.0
            fun writeString(value: String?) {}
            fun readString(): String? = null
            fun writeByteArray(value: ByteArray?) {}
            fun createByteArray(): ByteArray? = null
            fun writeStrongBinder(value: IBinder?) {}
            fun readStrongBinder(): IBinder? = null
            fun writeParcelable(value: Parcelable?, flags: Int) {}
        }
        interface Parcelable {
            fun describeContents(): Int = 0
            fun writeToParcel(dest: Parcel, flags: Int) {}
            interface Creator<T> {
                fun createFromParcel(source: Parcel): T
                fun newArray(size: Int): Array<T?>
            }
            companion object { const val PARCELABLE_WRITE_RETURN_VALUE: Int = 1 }
        }
        class ParcelFileDescriptor(fd: FileDescriptor?) : Parcelable, Closeable {
            override fun close() {}
        }
        """.trimIndent(),
    )

    private val runtimeStubs = SourceFile.kotlin(
        "BinderRuntimeStubs.kt",
        """
        package com.github.asl.binder
        import android.os.Binder
        import android.os.IBinder
        import android.os.Parcel
        import android.os.Parcelable
        import kotlinx.coroutines.CoroutineScope
        interface BinderServiceDescriptor<T : Any> {
            val descriptor: String
            fun asClient(binder: IBinder): T
            fun asBinder(impl: T, scope: CoroutineScope): Binder
        }
        object BinderRpc {
            const val TX_FIRST_METHOD: Int = 2
            fun binderOf(service: Any): IBinder = error("stub")
            fun binderOrNull(service: Any?): IBinder? = null
            fun <T : Parcelable> writeTyped(parcel: Parcel, value: T?, flags: Int) {}
            fun <T : Parcelable> writeTypedNonNull(parcel: Parcel, value: T, flags: Int) {}
            fun <T : Parcelable> readTyped(parcel: Parcel, type: Class<T>): T? = null
            fun <T : Parcelable> readTypedNonNull(parcel: Parcel, type: Class<T>): T = error("stub")
            fun <T : Parcelable> writePolymorphic(parcel: Parcel, value: T?, flags: Int) {}
            fun <T : Parcelable> readPolymorphic(parcel: Parcel, type: Class<T>): T? = null
        }
        open class BinderRpcClient(val binder: IBinder, val descriptor: String) {
            protected suspend fun <T> callSuspend(
                txCode: Int,
                writeArgs: (Parcel) -> Unit,
                readResult: (Parcel) -> T,
            ): T = error("stub")
            protected fun <T> callSync(
                txCode: Int,
                writeArgs: (Parcel) -> Unit,
                readResult: (Parcel) -> T,
            ): T = error("stub")
            protected fun callOneway(txCode: Int, writeArgs: (Parcel) -> Unit) {}
        }
        abstract class BinderRpcStub(
            descriptor: String,
            private val scope: CoroutineScope?,
        ) : Binder(descriptor) {
            protected class AsyncHeader
            protected fun readAsyncHeader(data: Parcel): AsyncHeader = AsyncHeader()
            protected fun dispatchAsyncRead(header: AsyncHeader, block: () -> Unit) = block()
            protected fun <T> dispatchAsync(
                header: AsyncHeader,
                writeResult: (Parcel, T) -> Unit,
                block: suspend () -> T,
            ) {}
            protected fun <T> dispatchSync(
                reply: Parcel?,
                writeResult: (Parcel, T) -> Unit,
                block: () -> T,
            ) {}
            protected fun dispatchOneway(block: () -> Unit) {}
            override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean =
                onMethodTransact(code, data, reply)
            protected abstract fun onMethodTransact(
                code: Int,
                data: Parcel,
                reply: Parcel?,
            ): Boolean
        }
        """.trimIndent(),
    )

    private fun compile(vararg userSources: SourceFile): Pair<JvmCompilationResult, List<File>> {
        val compilation = KotlinCompilation().apply {
            sources = listOf(androidStubs, runtimeStubs) + userSources
            inheritClassPath = true
            configureKsp {
                symbolProcessorProviders += BinderServiceProcessorProvider()
            }
        }
        val result = compilation.compile()
        val generated = compilation.kspSourcesDir
            .walkTopDown()
            .filter { it.isFile && it.extension == "kt" }
            .toList()
        return result to generated
    }

    @Test
    fun generatesUniqueTxConstantsNestedBindersAndCrossFileTypes() {
        val parcelableFile = SourceFile.kotlin(
            "Payload.kt",
            """
            package com.example.types
            import android.os.Parcelable
            data class Payload(val value: Int) : Parcelable
            """.trimIndent(),
        )
        val serviceFile = SourceFile.kotlin(
            "Services.kt",
            """
            package com.example.api
            import com.example.types.Payload
            import com.github.asl.binder.annotations.BinderService
            import com.github.asl.binder.annotations.Oneway

            @BinderService
            interface CollisionService {
                fun fooBar(payload: Payload): String
                fun foo_bar(count: Int): Int
                @Oneway
                fun ping()
            }

            class Alpha {
                @BinderService
                interface Control {
                    suspend fun run(input: Payload): Payload
                }
            }

            class Beta {
                @BinderService
                interface Control {
                    fun status(): Int
                }
            }
            """.trimIndent(),
        )
        val (result, generated) = compile(parcelableFile, serviceFile)
        assertEquals(result.messages, KotlinCompilation.ExitCode.OK, result.exitCode)
        val names = generated.map { it.name }.toSet()
        assertTrue(
            "Expected CollisionServiceBinder.kt, got $names",
            "CollisionServiceBinder.kt" in names,
        )
        assertTrue("Expected AlphaControlBinder.kt, got $names", "AlphaControlBinder.kt" in names)
        assertTrue("Expected BetaControlBinder.kt, got $names", "BetaControlBinder.kt" in names)

        val collisionSrc = generated.first { it.name == "CollisionServiceBinder.kt" }.readText()
        assertTrue(collisionSrc.contains("TX_0_FOO_BAR"))
        assertTrue(collisionSrc.contains("TX_1_FOO_BAR"))
        assertTrue(collisionSrc.contains("TX_2_PING"))
    }

    @Test
    fun rejectsInvalidSignaturesAndNonCloseableFdCollections() {
        val badProperty = SourceFile.kotlin(
            "BadProperty.kt",
            """
            package com.example.bad
            import com.github.asl.binder.annotations.BinderService
            @BinderService
            interface WithProperty {
                val version: Int
                fun ping(): Int
            }
            """.trimIndent(),
        )
        val (propRes, _) = compile(badProperty)
        assertEquals(KotlinCompilation.ExitCode.COMPILATION_ERROR, propRes.exitCode)
        assertTrue(propRes.messages.contains("Properties are not supported"))

        val badSignatures = SourceFile.kotlin(
            "BadSignatures.kt",
            """
            package com.example.bad
            import android.os.ParcelFileDescriptor
            import com.github.asl.binder.annotations.BinderService

            interface Parent {
                fun inherited(): Int
            }

            @BinderService
            interface Child : Parent {
                fun <T> generic(v: Int): Int
                fun String.ext(): Int
                fun variadic(vararg items: Int): Int
                suspend fun listFds(): List<ParcelFileDescriptor>
                suspend fun arrayFds(): Array<ParcelFileDescriptor?>
            }
            """.trimIndent(),
        )
        val (sigRes, sigFiles) = compile(badSignatures)
        assertEquals(KotlinCompilation.ExitCode.COMPILATION_ERROR, sigRes.exitCode)
        assertTrue(sigRes.messages.contains("Inherited method 'inherited'"))
        assertTrue(sigRes.messages.contains("Type parameters are not supported"))
        assertTrue(sigRes.messages.contains("Extension receivers are not supported"))
        assertTrue(sigRes.messages.contains("vararg parameters are not supported"))
        assertTrue(sigRes.messages.contains("holds ParcelFileDescriptor"))
        assertFalse(sigFiles.any { it.name == "ChildBinder.kt" })
    }

    @Test
    fun defersSymbolsWithUnresolvedTypesUntilLaterRound() {
        val service = SourceFile.kotlin(
            "Unresolved.kt",
            """
            package com.example.bad
            import com.github.asl.binder.annotations.BinderService
            @BinderService
            interface Broken {
                fun get(x: DoesNotExist): Int
            }
            """.trimIndent(),
        )
        val (result, generated) = compile(service)
        assertEquals(KotlinCompilation.ExitCode.COMPILATION_ERROR, result.exitCode)
        assertTrue(generated.isEmpty())
    }
}

package buildtools.gobind.codegen

import buildtools.gobind.codegen.KotlinEmitterHelpers.IndexedInterface
import buildtools.gobind.codegen.KotlinEmitterHelpers.ModuleIndex
import buildtools.gobind.codegen.KotlinEmitterHelpers.NATIVE_LIBRARY
import buildtools.gobind.codegen.KotlinEmitterHelpers.POINTER
import buildtools.gobind.codegen.KotlinEmitterHelpers.REFERENCE
import buildtools.gobind.codegen.KotlinEmitterHelpers.decodeBufferExpr
import buildtools.gobind.codegen.KotlinEmitterHelpers.encodeBufferValue
import buildtools.gobind.codegen.KotlinEmitterHelpers.fileSpecBuilder
import buildtools.gobind.ir.Function
import buildtools.gobind.ir.Primitive
import buildtools.gobind.ir.TypeName as IrTypeName
import buildtools.gobind.ir.TypeRef
import com.squareup.kotlinpoet.BYTE_ARRAY
import com.squareup.kotlinpoet.CodeBlock
import com.squareup.kotlinpoet.FileSpec
import com.squareup.kotlinpoet.FunSpec
import com.squareup.kotlinpoet.INT
import com.squareup.kotlinpoet.KModifier
import com.squareup.kotlinpoet.LONG
import com.squareup.kotlinpoet.PropertySpec
import com.squareup.kotlinpoet.TypeSpec

/** Emits module-level `GobindModule.kt` implementing `GoRuntime.CallbackDispatcher`. */
internal object CallbackModuleEmitter {
    private data class CallbackMethod(val iface: IndexedInterface, val method: Function)

    fun emitGobindModule(index: ModuleIndex): FileSpec {
        val syncCallbacks = ArrayList<CallbackMethod>()
        val asyncCallbacks = ArrayList<CallbackMethod>()
        for (pkg in index.module.packagesList) {
            for (iface in pkg.interfacesList) {
                if (!iface.usedKotlinToGo) {
                    continue
                }
                val indexed = index.iface(
                    IrTypeName.newBuilder()
                        .setGoImportPath(pkg.goImportPath)
                        .setGoName(iface.goName)
                        .build(),
                )
                for (m in iface.methodsList) {
                    if (m.hasContext) {
                        asyncCallbacks += CallbackMethod(indexed, m)
                    } else {
                        syncCallbacks += CallbackMethod(indexed, m)
                    }
                }
            }
        }

        val obj = TypeSpec.objectBuilder("GobindModule")
            .addModifiers(KModifier.INTERNAL)
            .addSuperinterface(index.goRuntime.nestedClass("CallbackDispatcher"))
            .addProperty(
                PropertySpec.builder("nativeLibrary", NATIVE_LIBRARY)
                    .delegate("lazy { %T.load(%S, this) }", index.goRuntime, index.module.libName)
                    .build(),
            )
            .addFunction(buildInvokeSyncFun(index, syncCallbacks))
            .addFunction(buildInvokeAsyncFun(index, asyncCallbacks))
            .build()

        return fileSpecBuilder(index.module.kotlinPackage, "GobindModule")
            .addType(obj)
            .build()
    }

    private fun buildInvokeSyncFun(index: ModuleIndex, callbacks: List<CallbackMethod>): FunSpec {
        val body = CodeBlock.builder()
        if (callbacks.isEmpty()) {
            body.addStatement(
                "%T.writeOutError(out3, %T.STATUS_ERROR, \"Unknown sync callback methodId: \$methodId\")",
                index.goRuntime,
                index.goRuntime,
            )
        } else {
            body.beginControlFlow("when (methodId)")
            for (cb in callbacks) {
                body.beginControlFlow("%L ->", cb.method.methodId)
                addCallbackDecodeStmts(body, index, cb)
                val callArgs = callbackArgList(cb.method)
                if (!cb.method.hasReturnType()) {
                    body.addStatement("__gobind_target.%N(%L)", cb.method.kotlinName, callArgs)
                    body.addStatement("%T.writeOutScalar(out3, 0L)", index.goRuntime)
                } else {
                    body.addStatement(
                        "val __gobind_res = __gobind_target.%N(%L)",
                        cb.method.kotlinName,
                        callArgs,
                    )
                    addSyncCallbackEncodeStmts(body, index, cb.method.returnType)
                }
                body.endControlFlow()
            }
            body.addStatement(
                "else -> %T.writeOutError(out3, %T.STATUS_ERROR, " +
                    "\"Unknown sync callback methodId: \$methodId\")",
                index.goRuntime,
                index.goRuntime,
            )
            body.endControlFlow()
        }
        return FunSpec.builder("invokeSync")
            .addModifiers(KModifier.OVERRIDE)
            .addParameter("methodId", INT)
            .addParameter("handle", LONG)
            .addParameter("args", BYTE_ARRAY)
            .addParameter("out3", POINTER)
            .addCode(body.build())
            .build()
    }

    private fun buildInvokeAsyncFun(index: ModuleIndex, callbacks: List<CallbackMethod>): FunSpec {
        val body = CodeBlock.builder()
        if (callbacks.isEmpty()) {
            body.addStatement(
                "%T.writeOutError(out3, %T.STATUS_ERROR, \"Unknown async callback methodId: \$methodId\")",
                index.goRuntime,
                index.goRuntime,
            )
            body.addStatement("return 1")
        } else {
            body.beginControlFlow("return when (methodId)")
            for (cb in callbacks) {
                body.beginControlFlow("%L ->", cb.method.methodId)
                addCallbackDecodeStmts(body, index, cb)
                val callArgs = callbackArgList(cb.method)
                body.beginControlFlow("%T.launchCallback(cbId)", index.goRuntime)
                if (!cb.method.hasReturnType()) {
                    body.addStatement("__gobind_target.%N(%L)", cb.method.kotlinName, callArgs)
                    body.addStatement("ByteArray(0)")
                } else {
                    body.addStatement(
                        "val __gobind_res = __gobind_target.%N(%L)",
                        cb.method.kotlinName,
                        callArgs,
                    )
                    body.addStatement("val __gobind_writer = %T()", index.goBufferWriter)
                    body.add(
                        encodeBufferValue(
                            writerName = "__gobind_writer",
                            valueCode = CodeBlock.of("__gobind_res"),
                            ref = cb.method.returnType,
                            index = index,
                            cloneHandle = true,
                        ),
                    )
                    body.addStatement("__gobind_writer.toByteArray()")
                }
                body.endControlFlow()
                body.addStatement("0")
                body.endControlFlow()
            }
            body.beginControlFlow("else ->")
            body.addStatement(
                "%T.writeOutError(out3, %T.STATUS_ERROR, \"Unknown async callback methodId: \$methodId\")",
                index.goRuntime,
                index.goRuntime,
            )
            body.addStatement("1")
            body.endControlFlow()
            body.endControlFlow()
        }
        return FunSpec.builder("invokeAsync")
            .addModifiers(KModifier.OVERRIDE)
            .addParameter("cbId", LONG)
            .addParameter("methodId", INT)
            .addParameter("handle", LONG)
            .addParameter("args", BYTE_ARRAY)
            .addParameter("out3", POINTER)
            .returns(INT)
            .addCode(body.build())
            .build()
    }

    private fun addCallbackDecodeStmts(
        body: CodeBlock.Builder,
        index: ModuleIndex,
        cb: CallbackMethod,
    ) {
        body.addStatement(
            "val __gobind_target = %T.getKotlinHandle(handle, %T::class.java)",
            index.goRuntime,
            cb.iface.className,
        )
        if (cb.method.paramsList.isNotEmpty()) {
            body.addStatement("val __gobind_reader = %T(args)", index.goBufferReader)
            val readerExpr = CodeBlock.of("__gobind_reader")
            for ((i, param) in cb.method.paramsList.withIndex()) {
                body.addStatement(
                    "val __gobind_p%L = %L",
                    i,
                    decodeBufferExpr(readerExpr, param.type, index),
                )
            }
        }
    }

    private fun callbackArgList(fn: Function): CodeBlock = if (fn.paramsList.isEmpty()) {
        CodeBlock.of("")
    } else {
        CodeBlock.of(fn.paramsList.indices.joinToString(", ") { "__gobind_p$it" })
    }

    private fun addSyncCallbackEncodeStmts(
        body: CodeBlock.Builder,
        index: ModuleIndex,
        ref: TypeRef,
    ) {
        when (ref.kindCase) {
            TypeRef.KindCase.PRIMITIVE -> addSyncCallbackPrimitiveEncode(body, index, ref.primitive)

            TypeRef.KindCase.RECORD -> {
                body.addStatement("val __gobind_writer = %T()", index.goBufferWriter)
                body.addStatement("__gobind_res.encodeTo(__gobind_writer)")
                body.addStatement(
                    "%T.writeOutBytes(out3, %T.STATUS_OK, __gobind_writer.toByteArray())",
                    index.goRuntime,
                    index.goRuntime,
                )
            }

            TypeRef.KindCase.HANDLE -> {
                body.beginControlFlow("try")
                body.addStatement(
                    "%T.writeOutScalar(out3, %T.cloneHandle(__gobind_res.borrowHandle()))",
                    index.goRuntime,
                    index.goRuntime,
                )
                body.nextControlFlow("finally")
                body.addStatement("%T.reachabilityFence(__gobind_res)", REFERENCE)
                body.endControlFlow()
            }

            TypeRef.KindCase.IFACE -> body.addStatement(
                "%T.writeOutScalar(out3, %T.insertKotlinHandle(__gobind_res))",
                index.goRuntime,
                index.goRuntime,
            )

            TypeRef.KindCase.KIND_NOT_SET, null ->
                throw IllegalArgumentException("Unset TypeRef kind")
        }
    }

    private fun addSyncCallbackPrimitiveEncode(
        body: CodeBlock.Builder,
        index: ModuleIndex,
        primitive: Primitive,
    ) {
        when (primitive) {
            Primitive.BOOL -> body.addStatement(
                "%T.writeOutScalar(out3, if (__gobind_res) 1L else 0L)",
                index.goRuntime,
            )

            Primitive.INT32, Primitive.UINT32 -> body.addStatement(
                "%T.writeOutScalar(out3, __gobind_res.toLong())",
                index.goRuntime,
            )

            Primitive.INT64 -> body.addStatement(
                "%T.writeOutScalar(out3, __gobind_res)",
                index.goRuntime,
            )

            Primitive.UINT64 -> body.addStatement(
                "%T.writeOutScalar(out3, __gobind_res.toLong())",
                index.goRuntime,
            )

            Primitive.FLOAT32 -> body.addStatement(
                "%T.writeOutScalar(out3, __gobind_res.toRawBits().toLong() and 0xFFFFFFFFL)",
                index.goRuntime,
            )

            Primitive.FLOAT64 -> body.addStatement(
                "%T.writeOutScalar(out3, __gobind_res.toRawBits())",
                index.goRuntime,
            )

            Primitive.STRING -> body.addStatement(
                "%T.writeOutBytes(out3, %T.STATUS_OK, __gobind_res.toByteArray(Charsets.UTF_8))",
                index.goRuntime,
                index.goRuntime,
            )

            Primitive.BYTES -> body.addStatement(
                "%T.writeOutBytes(out3, %T.STATUS_OK, __gobind_res)",
                index.goRuntime,
                index.goRuntime,
            )

            Primitive.PRIMITIVE_UNSPECIFIED, Primitive.UNRECOGNIZED ->
                throw IllegalArgumentException("Unsupported primitive: $primitive")
        }
    }
}

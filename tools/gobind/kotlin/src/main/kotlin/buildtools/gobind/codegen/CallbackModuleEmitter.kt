package buildtools.gobind.codegen

import buildtools.gobind.codegen.KotlinEmitterHelpers.BYTE_BUFFER
import buildtools.gobind.codegen.KotlinEmitterHelpers.CallbackArgsMode
import buildtools.gobind.codegen.KotlinEmitterHelpers.IndexedInterface
import buildtools.gobind.codegen.KotlinEmitterHelpers.ModuleIndex
import buildtools.gobind.codegen.KotlinEmitterHelpers.NATIVE_LIBRARY
import buildtools.gobind.codegen.KotlinEmitterHelpers.POINTER
import buildtools.gobind.codegen.KotlinEmitterHelpers.REFERENCE
import buildtools.gobind.codegen.KotlinEmitterHelpers.callbackArgsMode
import buildtools.gobind.codegen.KotlinEmitterHelpers.decodeScalarExpr
import buildtools.gobind.codegen.KotlinEmitterHelpers.fileSpecBuilder
import buildtools.gobind.codegen.KotlinEmitterHelpers.isWireType
import buildtools.gobind.codegen.WireCodecEmitter.decodeBufferExpr
import buildtools.gobind.codegen.WireCodecEmitter.encodeBufferValue
import buildtools.gobind.codegen.WireCodecEmitter.encodedSizeExpr
import buildtools.gobind.ir.Function
import buildtools.gobind.ir.Primitive
import buildtools.gobind.ir.TypeName as IrTypeName
import buildtools.gobind.ir.TypeRef
import com.squareup.kotlinpoet.AnnotationSpec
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
                "return %T.writeOutError(outFrame, %T.STATUS_ERROR, " +
                    "\"Unknown sync callback methodId: \$methodId\")",
                index.goRuntime,
                index.goRuntime,
            )
        } else {
            body.beginControlFlow("return when (methodId)")
            for (cb in callbacks) {
                body.beginControlFlow("%L ->", cb.method.methodId)
                addCallbackDecodeStmts(body, index, cb)
                val callArgs = callbackArgList(cb.method)
                if (!cb.method.hasReturnType()) {
                    body.addStatement("__gobind_target.%N(%L)", cb.method.kotlinName, callArgs)
                    body.addStatement("%T.writeOutScalar(outFrame, 0L)", index.goRuntime)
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
                "else -> %T.writeOutError(outFrame, %T.STATUS_ERROR, " +
                    "\"Unknown sync callback methodId: \$methodId\")",
                index.goRuntime,
                index.goRuntime,
            )
            body.endControlFlow()
        }
        val builder = FunSpec.builder("invokeSync")
            .addModifiers(KModifier.OVERRIDE)
            .addParameter("methodId", INT)
            .addParameter("handle", LONG)
            .addParameter("arg0", LONG)
            .addParameter("argsBuf", BYTE_BUFFER)
            .addParameter("outFrame", POINTER)
            .returns(INT)
            .addCode(body.build())
        if (hasUnusedDispatcherParam(callbacks)) {
            builder.addAnnotation(suppressUnusedParameter())
        }
        return builder.build()
    }

    private fun buildInvokeAsyncFun(index: ModuleIndex, callbacks: List<CallbackMethod>): FunSpec {
        val body = CodeBlock.builder()
        if (callbacks.isEmpty()) {
            body.addStatement(
                "return %T.writeOutError(outFrame, %T.STATUS_ERROR, " +
                    "\"Unknown async callback methodId: \$methodId\")",
                index.goRuntime,
                index.goRuntime,
            )
        } else {
            body.beginControlFlow("return when (methodId)")
            for (cb in callbacks) {
                body.beginControlFlow("%L ->", cb.method.methodId)
                addCallbackDecodeStmts(body, index, cb)
                addAsyncCallbackLaunchStmts(body, index, cb.method)
                body.addStatement("%T.STATUS_OK", index.goRuntime)
                body.endControlFlow()
            }
            body.addStatement(
                "else -> %T.writeOutError(outFrame, %T.STATUS_ERROR, " +
                    "\"Unknown async callback methodId: \$methodId\")",
                index.goRuntime,
                index.goRuntime,
            )
            body.endControlFlow()
        }
        val builder = FunSpec.builder("invokeAsync")
            .addModifiers(KModifier.OVERRIDE)
            .addParameter("cbId", LONG)
            .addParameter("methodId", INT)
            .addParameter("handle", LONG)
            .addParameter("arg0", LONG)
            .addParameter("argsBuf", BYTE_BUFFER)
            .addParameter("outFrame", POINTER)
            .returns(INT)
            .addCode(body.build())
        if (hasUnusedDispatcherParam(callbacks)) {
            builder.addAnnotation(suppressUnusedParameter())
        }
        return builder.build()
    }

    private fun hasUnusedDispatcherParam(callbacks: List<CallbackMethod>): Boolean {
        if (callbacks.isEmpty()) {
            return true
        }
        var usesArg0 = false
        var usesArgsBuf = false
        for (cb in callbacks) {
            when (callbackArgsMode(cb.method)) {
                CallbackArgsMode.NONE -> Unit

                CallbackArgsMode.SINGLE_SCALAR -> usesArg0 = true

                CallbackArgsMode.SINGLE_STRING,
                CallbackArgsMode.SINGLE_BYTES,
                CallbackArgsMode.WIRE_BUFFER,
                -> usesArgsBuf = true
            }
        }
        return !usesArg0 || !usesArgsBuf
    }

    private fun suppressUnusedParameter(): AnnotationSpec = AnnotationSpec.builder(Suppress::class)
        .addMember("%S", "UNUSED_PARAMETER")
        .build()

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
        when (callbackArgsMode(cb.method)) {
            CallbackArgsMode.NONE -> Unit

            CallbackArgsMode.SINGLE_SCALAR -> body.addStatement(
                "val __gobind_p0 = %L",
                decodeScalarExpr(CodeBlock.of("arg0"), cb.method.paramsList[0].type, index),
            )

            CallbackArgsMode.SINGLE_STRING -> body.addStatement(
                "val __gobind_p0 = %T.readUtf8(argsBuf)",
                index.goCallFrame,
            )

            CallbackArgsMode.SINGLE_BYTES -> body.addStatement(
                "val __gobind_p0 = %T.readRawBytes(argsBuf)",
                index.goCallFrame,
            )

            CallbackArgsMode.WIRE_BUFFER -> {
                body.addStatement("val __gobind_reader = %T(argsBuf)", index.goBufferReader)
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
        if (!isWireType(ref)) {
            if (ref.kindCase == TypeRef.KindCase.HANDLE) {
                body.beginControlFlow("try")
                body.addStatement(
                    "%T.writeOutScalar(outFrame, %T.cloneHandle(__gobind_res.borrowHandle()))",
                    index.goRuntime,
                    index.goRuntime,
                )
                body.nextControlFlow("finally")
                body.addStatement("%T.reachabilityFence(__gobind_res)", REFERENCE)
                body.endControlFlow()
            } else {
                body.addStatement(
                    "%T.writeOutScalar(outFrame, %L)",
                    index.goRuntime,
                    scalarToLongExpr("__gobind_res", ref, index),
                )
            }
            return
        }
        when (ref.kindCase) {
            TypeRef.KindCase.PRIMITIVE -> when (ref.primitive) {
                Primitive.STRING -> body.addStatement(
                    "%T.writeOutString(outFrame, %T.STATUS_OK, __gobind_res)",
                    index.goRuntime,
                    index.goRuntime,
                )

                Primitive.BYTES -> body.addStatement(
                    "%T.writeOutBytes(outFrame, %T.STATUS_OK, __gobind_res)",
                    index.goRuntime,
                    index.goRuntime,
                )

                else -> throw IllegalArgumentException(
                    "Unexpected wire primitive: ${ref.primitive}",
                )
            }

            TypeRef.KindCase.RECORD -> body.addStatement(
                "%T.writeOutRecord(outFrame, __gobind_res.encodedSize()) " +
                    "{ __gobind_res.encodeTo(it) }",
                index.goRuntime,
            )

            TypeRef.KindCase.SLICE -> {
                body.add(
                    "%T.writeOutRecord(outFrame, %L) { __gobind_w ->\n",
                    index.goRuntime,
                    encodedSizeExpr(CodeBlock.of("__gobind_res"), ref, index),
                )
                body.indent()
                body.add(encodeBufferValue("__gobind_w", CodeBlock.of("__gobind_res"), ref))
                body.unindent()
                body.add("}\n")
            }

            else -> throw IllegalArgumentException("Unexpected wire return kind: ${ref.kindCase}")
        }
    }

    private fun addAsyncCallbackLaunchStmts(
        body: CodeBlock.Builder,
        index: ModuleIndex,
        fn: Function,
    ) {
        val callArgs = callbackArgList(fn)
        if (!fn.hasReturnType()) {
            body.beginControlFlow("%T.launchCallbackUnit(cbId)", index.goRuntime)
            body.addStatement("__gobind_target.%N(%L)", fn.kotlinName, callArgs)
            body.endControlFlow()
            return
        }
        val ref = fn.returnType
        if (!isWireType(ref)) {
            body.beginControlFlow("%T.launchCallbackScalar(cbId)", index.goRuntime)
            body.addStatement(
                "val __gobind_res = __gobind_target.%N(%L)",
                fn.kotlinName,
                callArgs,
            )
            if (ref.kindCase == TypeRef.KindCase.HANDLE) {
                body.beginControlFlow("try")
                body.addStatement("%T.cloneHandle(__gobind_res.borrowHandle())", index.goRuntime)
                body.nextControlFlow("finally")
                body.addStatement("%T.reachabilityFence(__gobind_res)", REFERENCE)
                body.endControlFlow()
            } else {
                body.addStatement("%L", scalarToLongExpr("__gobind_res", ref, index))
            }
            body.endControlFlow()
            return
        }
        when (ref.kindCase) {
            TypeRef.KindCase.PRIMITIVE -> when (ref.primitive) {
                Primitive.STRING -> {
                    body.beginControlFlow("%T.launchCallbackString(cbId)", index.goRuntime)
                    body.addStatement("__gobind_target.%N(%L)", fn.kotlinName, callArgs)
                    body.endControlFlow()
                }

                Primitive.BYTES -> {
                    body.beginControlFlow("%T.launchCallbackBytes(cbId)", index.goRuntime)
                    body.addStatement("__gobind_target.%N(%L)", fn.kotlinName, callArgs)
                    body.endControlFlow()
                }

                else -> throw IllegalArgumentException(
                    "Unexpected wire primitive: ${ref.primitive}",
                )
            }

            TypeRef.KindCase.RECORD -> {
                body.beginControlFlow(
                    "%T.launchCallbackRecord(cbId, { it.encodedSize() }, " +
                        "{ v, w -> v.encodeTo(w) })",
                    index.goRuntime,
                )
                body.addStatement("__gobind_target.%N(%L)", fn.kotlinName, callArgs)
                body.endControlFlow()
            }

            TypeRef.KindCase.SLICE -> {
                body.beginControlFlow(
                    "%T.launchCallbackRecord(cbId, { __gobind_v -> %L }, " +
                        "{ __gobind_v, __gobind_w -> %L })",
                    index.goRuntime,
                    encodedSizeExpr(CodeBlock.of("__gobind_v"), ref, index),
                    encodeBufferValue("__gobind_w", CodeBlock.of("__gobind_v"), ref),
                )
                body.addStatement("__gobind_target.%N(%L)", fn.kotlinName, callArgs)
                body.endControlFlow()
            }

            else -> throw IllegalArgumentException("Unexpected wire return kind: ${ref.kindCase}")
        }
    }

    private fun scalarToLongExpr(valueName: String, ref: TypeRef, index: ModuleIndex): CodeBlock =
        when (ref.kindCase) {
            TypeRef.KindCase.PRIMITIVE -> when (ref.primitive) {
                Primitive.BOOL -> CodeBlock.of("if (%N) 1L else 0L", valueName)

                Primitive.INT32, Primitive.UINT32 -> CodeBlock.of("%N.toLong()", valueName)

                Primitive.INT64 -> CodeBlock.of("%N", valueName)

                Primitive.UINT64 -> CodeBlock.of("%N.toLong()", valueName)

                Primitive.FLOAT32 -> CodeBlock.of(
                    "%N.toRawBits().toLong() and 0xFFFFFFFFL",
                    valueName,
                )

                Primitive.FLOAT64 -> CodeBlock.of("%N.toRawBits()", valueName)

                Primitive.STRING, Primitive.BYTES,
                Primitive.PRIMITIVE_UNSPECIFIED, Primitive.UNRECOGNIZED, null,
                -> throw IllegalArgumentException("Not a scalar primitive: ${ref.primitive}")
            }

            TypeRef.KindCase.IFACE -> CodeBlock.of(
                "%T.insertKotlinHandle(%N)",
                index.goRuntime,
                valueName,
            )

            TypeRef.KindCase.HANDLE,
            TypeRef.KindCase.RECORD,
            TypeRef.KindCase.SLICE,
            TypeRef.KindCase.KIND_NOT_SET,
            null,
            ->
                throw IllegalArgumentException("Not a direct scalar return kind: ${ref.kindCase}")
        }
}

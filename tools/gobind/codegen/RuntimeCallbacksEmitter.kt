package buildtools.gobind.codegen

import buildtools.gobind.codegen.KotlinEmitterHelpers.POINTER
import com.squareup.kotlinpoet.BOOLEAN
import com.squareup.kotlinpoet.BYTE_ARRAY
import com.squareup.kotlinpoet.ClassName
import com.squareup.kotlinpoet.FunSpec
import com.squareup.kotlinpoet.INT
import com.squareup.kotlinpoet.KModifier
import com.squareup.kotlinpoet.LONG
import com.squareup.kotlinpoet.LambdaTypeName
import com.squareup.kotlinpoet.MemberName
import com.squareup.kotlinpoet.ParameterizedTypeName.Companion.parameterizedBy
import com.squareup.kotlinpoet.PropertySpec
import com.squareup.kotlinpoet.TypeSpec
import com.squareup.kotlinpoet.TypeVariableName
import com.squareup.kotlinpoet.UNIT

/** Builds JNA callback types, `NativeBridge`, and coroutine call slots for `GoRuntime`. */
internal object RuntimeCallbacksEmitter {
    private val CALLBACK = ClassName("com.sun.jna", "Callback")
    private val CANCELLABLE_CONTINUATION =
        ClassName("kotlinx.coroutines", "CancellableContinuation")
    private val CANCELLATION_EXCEPTION = ClassName("kotlinx.coroutines", "CancellationException")
    private val JOB = ClassName("kotlinx.coroutines", "Job")
    private val RESUME = MemberName("kotlin.coroutines", "resume")
    private val RESUME_WITH_EXCEPTION = MemberName("kotlin.coroutines", "resumeWithException")

    fun buildCallbackDispatcher(): TypeSpec = TypeSpec.interfaceBuilder("CallbackDispatcher")
        .addFunction(
            FunSpec.builder("invokeSync")
                .addModifiers(KModifier.ABSTRACT)
                .addParameter("methodId", INT)
                .addParameter("handle", LONG)
                .addParameter("args", BYTE_ARRAY)
                .addParameter("out3", POINTER)
                .build(),
        )
        .addFunction(
            FunSpec.builder("invokeAsync")
                .addModifiers(KModifier.ABSTRACT)
                .addParameter("cbId", LONG)
                .addParameter("methodId", INT)
                .addParameter("handle", LONG)
                .addParameter("args", BYTE_ARRAY)
                .addParameter("out3", POINTER)
                .returns(INT)
                .build(),
        )
        .build()

    fun buildNativeBridge(): TypeSpec = TypeSpec.objectBuilder("NativeBridge")
        .addModifiers(KModifier.INTERNAL)
        .addFunction(
            FunSpec.builder("gobind_init_callbacks")
                .addAnnotation(JvmStatic::class)
                .addModifiers(KModifier.EXTERNAL)
                .addParameter("doneFn", POINTER)
                .addParameter("cancelFn", POINTER)
                .addParameter("dropFn", POINTER)
                .addParameter("syncFn", POINTER)
                .addParameter("asyncFn", POINTER)
                .build(),
        )
        .addFunction(
            FunSpec.builder("gobind_free")
                .addAnnotation(JvmStatic::class)
                .addModifiers(KModifier.EXTERNAL)
                .addParameter("ptr", POINTER)
                .build(),
        )
        .addFunction(
            FunSpec.builder("gobind_alloc")
                .addAnnotation(JvmStatic::class)
                .addModifiers(KModifier.EXTERNAL)
                .addParameter("size", INT)
                .returns(POINTER.copy(nullable = true))
                .build(),
        )
        .addFunction(
            FunSpec.builder("gobind_release_handle")
                .addAnnotation(JvmStatic::class)
                .addModifiers(KModifier.EXTERNAL)
                .addParameter("handle", LONG)
                .build(),
        )
        .addFunction(
            FunSpec.builder("gobind_clone_handle")
                .addAnnotation(JvmStatic::class)
                .addModifiers(KModifier.EXTERNAL)
                .addParameter("handle", LONG)
                .returns(LONG)
                .build(),
        )
        .addFunction(
            FunSpec.builder("gobind_cancel_go_call")
                .addAnnotation(JvmStatic::class)
                .addModifiers(KModifier.EXTERNAL)
                .addParameter("callId", LONG)
                .build(),
        )
        .addFunction(
            FunSpec.builder("gobind_complete_kotlin_call")
                .addAnnotation(JvmStatic::class)
                .addModifiers(KModifier.EXTERNAL)
                .addParameter("cbId", LONG)
                .addParameter("status", INT)
                .addParameter("data", BYTE_ARRAY.copy(nullable = true))
                .addParameter("dataLen", INT)
                .build(),
        )
        .build()

    fun buildPendingGoCall(goException: ClassName): TypeSpec {
        val tVar = TypeVariableName("T")
        val decodeType = LambdaTypeName.get(parameters = arrayOf(BYTE_ARRAY), returnType = tVar)
        val cancelType = LambdaTypeName.get(parameters = arrayOf(tVar), returnType = UNIT)
            .copy(nullable = true)
        return TypeSpec.classBuilder("PendingGoCall")
            .addModifiers(KModifier.PRIVATE)
            .addTypeVariable(tVar)
            .primaryConstructor(
                FunSpec.constructorBuilder()
                    .addParameter("cont", CANCELLABLE_CONTINUATION.parameterizedBy(tVar))
                    .addParameter("decode", decodeType)
                    .addParameter("onCancelValue", cancelType)
                    .build(),
            )
            .addProperty(
                PropertySpec.builder(
                    "cont",
                    CANCELLABLE_CONTINUATION.parameterizedBy(tVar),
                    KModifier.PRIVATE,
                )
                    .initializer("cont")
                    .build(),
            )
            .addProperty(
                PropertySpec.builder("decode", decodeType, KModifier.PRIVATE)
                    .initializer("decode")
                    .build(),
            )
            .addProperty(
                PropertySpec.builder("onCancelValue", cancelType, KModifier.PRIVATE)
                    .initializer("onCancelValue")
                    .build(),
            )
            .addFunction(buildPendingCompleteFun(goException))
            .build()
    }

    private fun buildPendingCompleteFun(goException: ClassName): FunSpec =
        FunSpec.builder("complete")
            .addParameter("status", INT)
            .addParameter("bytes", BYTE_ARRAY)
            .beginControlFlow("when (status)")
            .beginControlFlow("STATUS_OK ->")
            .beginControlFlow("val value = try")
            .addStatement("decode(bytes)")
            .nextControlFlow("catch (t: Throwable)")
            .addStatement("if (cont.isActive) cont.%M(t)", RESUME_WITH_EXCEPTION)
            .addStatement("return")
            .endControlFlow()
            .addStatement("val cancelHandler = onCancelValue")
            .beginControlFlow("if (cancelHandler != null)")
            .addStatement("cont.resume(value) { _, leaked, _ -> cancelHandler(leaked) }")
            .nextControlFlow("else")
            .addStatement("cont.%M(value)", RESUME)
            .endControlFlow()
            .endControlFlow()
            .beginControlFlow("STATUS_CANCELED ->")
            .beginControlFlow("if (cont.isActive)")
            .addStatement(
                "cont.%M(%T(bytes.toString(Charsets.UTF_8)))",
                RESUME_WITH_EXCEPTION,
                CANCELLATION_EXCEPTION,
            )
            .endControlFlow()
            .endControlFlow()
            .beginControlFlow("else ->")
            .beginControlFlow("if (cont.isActive)")
            .addStatement(
                "cont.%M(%T(bytes.toString(Charsets.UTF_8)))",
                RESUME_WITH_EXCEPTION,
                goException,
            )
            .endControlFlow()
            .endControlFlow()
            .endControlFlow()
            .build()

    fun buildCallbackSlot(): TypeSpec = TypeSpec.classBuilder("CallbackSlot")
        .addModifiers(KModifier.PRIVATE)
        .addProperty(
            PropertySpec.builder("canceled", BOOLEAN, KModifier.PRIVATE)
                .addAnnotation(Volatile::class)
                .mutable(true)
                .initializer("false")
                .build(),
        )
        .addProperty(
            PropertySpec.builder("job", JOB.copy(nullable = true), KModifier.PRIVATE)
                .addAnnotation(Volatile::class)
                .mutable(true)
                .initializer("null")
                .build(),
        )
        .addFunction(
            FunSpec.builder("attachJob")
                .addParameter("j", JOB)
                .addStatement("job = j")
                .beginControlFlow("if (canceled)")
                .addStatement("j.cancel()")
                .endControlFlow()
                .build(),
        )
        .addFunction(
            FunSpec.builder("cancel")
                .addStatement("canceled = true")
                .addStatement("job?.cancel()")
                .build(),
        )
        .build()

    fun buildCallbackInterfaces(): List<TypeSpec> = listOf(
        callbackInterface("OnGoCallDone") {
            addParameter("callId", LONG)
            addParameter("status", INT)
            addParameter("dataPtr", POINTER.copy(nullable = true))
            addParameter("dataLen", INT)
        },
        callbackInterface("OnCancelKotlinCall") {
            addParameter("cbId", LONG)
        },
        callbackInterface("OnDropKotlinHandle") {
            addParameter("handle", LONG)
        },
        callbackInterface("OnInvokeKotlinSync") {
            addParameter("methodId", INT)
            addParameter("handle", LONG)
            addParameter("argsPtr", POINTER.copy(nullable = true))
            addParameter("argsLen", INT)
            addParameter("out3", POINTER)
        },
        callbackInterface("OnInvokeKotlinAsync") {
            addParameter("cbId", LONG)
            addParameter("methodId", INT)
            addParameter("handle", LONG)
            addParameter("argsPtr", POINTER.copy(nullable = true))
            addParameter("argsLen", INT)
            addParameter("out3", POINTER)
            returns(INT)
        },
    )

    private fun callbackInterface(name: String, configure: FunSpec.Builder.() -> Unit): TypeSpec =
        TypeSpec.interfaceBuilder(name)
            .addModifiers(KModifier.INTERNAL)
            .addSuperinterface(CALLBACK)
            .addFunction(
                FunSpec.builder("invoke")
                    .addModifiers(KModifier.ABSTRACT)
                    .apply(configure)
                    .build(),
            )
            .build()

    fun buildCallbackInstances(goRuntime: ClassName): List<PropertySpec> = listOf(
        buildOnGoCallDoneProp(goRuntime.nestedClass("OnGoCallDone")),
        buildOnCancelKotlinCallProp(goRuntime.nestedClass("OnCancelKotlinCall")),
        buildOnDropKotlinHandleProp(goRuntime.nestedClass("OnDropKotlinHandle")),
        buildOnInvokeKotlinSyncProp(goRuntime.nestedClass("OnInvokeKotlinSync")),
        buildOnInvokeKotlinAsyncProp(goRuntime.nestedClass("OnInvokeKotlinAsync")),
    )

    private fun buildOnGoCallDoneProp(iface: ClassName): PropertySpec {
        val impl = TypeSpec.anonymousClassBuilder()
            .addSuperinterface(iface)
            .addFunction(
                FunSpec.builder("invoke")
                    .addModifiers(KModifier.OVERRIDE)
                    .addParameter("callId", LONG)
                    .addParameter("status", INT)
                    .addParameter("dataPtr", POINTER.copy(nullable = true))
                    .addParameter("dataLen", INT)
                    .beginControlFlow("try")
                    .addStatement("val bytes = readCallbackBytes(dataPtr, dataLen)")
                    .addStatement("val slot = inFlightGoCalls.remove(callId) ?: return")
                    .addStatement("slot.complete(status, bytes)")
                    .nextControlFlow("catch (_: Throwable)")
                    .endControlFlow()
                    .build(),
            )
            .build()
        return PropertySpec.builder("onGoCallDoneCb", iface, KModifier.PRIVATE)
            .initializer("%L", impl)
            .build()
    }

    private fun buildOnCancelKotlinCallProp(iface: ClassName): PropertySpec {
        val impl = TypeSpec.anonymousClassBuilder()
            .addSuperinterface(iface)
            .addFunction(
                FunSpec.builder("invoke")
                    .addModifiers(KModifier.OVERRIDE)
                    .addParameter("cbId", LONG)
                    .beginControlFlow("try")
                    .addStatement("inFlightKotlinCalls[cbId]?.cancel()")
                    .nextControlFlow("catch (_: Throwable)")
                    .endControlFlow()
                    .build(),
            )
            .build()
        return PropertySpec.builder("onCancelKotlinCallCb", iface, KModifier.PRIVATE)
            .initializer("%L", impl)
            .build()
    }

    private fun buildOnDropKotlinHandleProp(iface: ClassName): PropertySpec {
        val impl = TypeSpec.anonymousClassBuilder()
            .addSuperinterface(iface)
            .addFunction(
                FunSpec.builder("invoke")
                    .addModifiers(KModifier.OVERRIDE)
                    .addParameter("handle", LONG)
                    .beginControlFlow("try")
                    .addStatement("kotlinHandles.remove(handle)")
                    .nextControlFlow("catch (_: Throwable)")
                    .endControlFlow()
                    .build(),
            )
            .build()
        return PropertySpec.builder("onDropKotlinHandleCb", iface, KModifier.PRIVATE)
            .initializer("%L", impl)
            .build()
    }

    private fun buildOnInvokeKotlinSyncProp(iface: ClassName): PropertySpec {
        val impl = TypeSpec.anonymousClassBuilder()
            .addSuperinterface(iface)
            .addFunction(
                FunSpec.builder("invoke")
                    .addModifiers(KModifier.OVERRIDE)
                    .addParameter("methodId", INT)
                    .addParameter("handle", LONG)
                    .addParameter("argsPtr", POINTER.copy(nullable = true))
                    .addParameter("argsLen", INT)
                    .addParameter("out3", POINTER)
                    .beginControlFlow("try")
                    .addStatement("val args = readCallbackBytes(argsPtr, argsLen)")
                    .addStatement("val dispatcher = activeDispatcher")
                    .beginControlFlow("if (dispatcher == null)")
                    .addStatement(
                        "writeOutErrorSafe(out3, STATUS_ERROR, %S)",
                        "No CallbackDispatcher registered",
                    )
                    .addStatement("return")
                    .endControlFlow()
                    .addStatement("dispatcher.invokeSync(methodId, handle, args, out3)")
                    .nextControlFlow("catch (e: %T)", CANCELLATION_EXCEPTION)
                    .addStatement(
                        "writeOutErrorSafe(out3, STATUS_CANCELED, e.message ?: %S)",
                        "canceled",
                    )
                    .nextControlFlow("catch (t: Throwable)")
                    .addStatement(
                        "writeOutErrorSafe(out3, STATUS_ERROR, t.message ?: t.javaClass.name)",
                    )
                    .endControlFlow()
                    .build(),
            )
            .build()
        return PropertySpec.builder("onInvokeKotlinSyncCb", iface, KModifier.PRIVATE)
            .initializer("%L", impl)
            .build()
    }

    private fun buildOnInvokeKotlinAsyncProp(iface: ClassName): PropertySpec {
        val impl = TypeSpec.anonymousClassBuilder()
            .addSuperinterface(iface)
            .addFunction(
                FunSpec.builder("invoke")
                    .addModifiers(KModifier.OVERRIDE)
                    .addParameter("cbId", LONG)
                    .addParameter("methodId", INT)
                    .addParameter("handle", LONG)
                    .addParameter("argsPtr", POINTER.copy(nullable = true))
                    .addParameter("argsLen", INT)
                    .addParameter("out3", POINTER)
                    .returns(INT)
                    .beginControlFlow("return try")
                    .addStatement("val args = readCallbackBytes(argsPtr, argsLen)")
                    .addStatement("val dispatcher = activeDispatcher")
                    .beginControlFlow("if (dispatcher == null)")
                    .addStatement(
                        "writeOutErrorSafe(out3, STATUS_ERROR, %S)",
                        "No CallbackDispatcher registered",
                    )
                    .addStatement("1")
                    .nextControlFlow("else")
                    .addStatement("dispatcher.invokeAsync(cbId, methodId, handle, args, out3)")
                    .endControlFlow()
                    .nextControlFlow("catch (e: %T)", CANCELLATION_EXCEPTION)
                    .addStatement(
                        "writeOutErrorSafe(out3, STATUS_CANCELED, e.message ?: %S)",
                        "canceled",
                    )
                    .addStatement("STATUS_CANCELED")
                    .nextControlFlow("catch (t: Throwable)")
                    .addStatement(
                        "writeOutErrorSafe(out3, STATUS_ERROR, t.message ?: t.javaClass.name)",
                    )
                    .addStatement("STATUS_ERROR")
                    .endControlFlow()
                    .build(),
            )
            .build()
        return PropertySpec.builder("onInvokeKotlinAsyncCb", iface, KModifier.PRIVATE)
            .initializer("%L", impl)
            .build()
    }
}

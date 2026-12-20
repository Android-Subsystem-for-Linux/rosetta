package buildtools.gobind.codegen

import buildtools.gobind.codegen.KotlinEmitterHelpers.ATOMIC_LONG
import buildtools.gobind.codegen.KotlinEmitterHelpers.BYTE_BUFFER
import buildtools.gobind.codegen.KotlinEmitterHelpers.EmittedOutput
import buildtools.gobind.codegen.KotlinEmitterHelpers.NATIVE
import buildtools.gobind.codegen.KotlinEmitterHelpers.NATIVE_LIBRARY
import buildtools.gobind.codegen.KotlinEmitterHelpers.POINTER
import buildtools.gobind.codegen.KotlinEmitterHelpers.RUNNABLE
import buildtools.gobind.codegen.KotlinEmitterHelpers.fileSpecBuilder
import buildtools.gobind.codegen.KotlinEmitterHelpers.renderFiles
import com.squareup.kotlinpoet.ANY
import com.squareup.kotlinpoet.BYTE_ARRAY
import com.squareup.kotlinpoet.ClassName
import com.squareup.kotlinpoet.CodeBlock
import com.squareup.kotlinpoet.FileSpec
import com.squareup.kotlinpoet.FunSpec
import com.squareup.kotlinpoet.INT
import com.squareup.kotlinpoet.KModifier
import com.squareup.kotlinpoet.LONG
import com.squareup.kotlinpoet.LONG_ARRAY
import com.squareup.kotlinpoet.LambdaTypeName
import com.squareup.kotlinpoet.MemberName
import com.squareup.kotlinpoet.ParameterSpec
import com.squareup.kotlinpoet.ParameterizedTypeName.Companion.parameterizedBy
import com.squareup.kotlinpoet.PropertySpec
import com.squareup.kotlinpoet.STAR
import com.squareup.kotlinpoet.STRING
import com.squareup.kotlinpoet.TypeSpec
import com.squareup.kotlinpoet.TypeVariableName
import com.squareup.kotlinpoet.UNIT

/** Generates the shared pure-Kotlin JNA runtime (`GoException`, `GoBuffer`, `GoRuntime`). */
object RuntimeEmitter {
    private val CALLBACK_REFERENCE = ClassName("com.sun.jna", "CallbackReference")
    private val CALLBACK_THREAD_INIT = ClassName("com.sun.jna", "CallbackThreadInitializer")
    private val CLEANER = ClassName("java.lang.ref", "Cleaner")
    private val CONCURRENT_HASH_MAP = ClassName("java.util.concurrent", "ConcurrentHashMap")
    private val ILLEGAL_STATE_EXCEPTION = ClassName("java.lang", "IllegalStateException")
    private val OUT_OF_MEMORY_ERROR = ClassName("java.lang", "OutOfMemoryError")
    private val THREAD = ClassName("java.lang", "Thread")
    private val JAVA_CLASS = ClassName("java.lang", "Class")
    private val PAIR = ClassName("kotlin", "Pair")
    private val CANCELLATION_EXCEPTION = ClassName("kotlinx.coroutines", "CancellationException")
    private val COROUTINE_SCOPE = ClassName("kotlinx.coroutines", "CoroutineScope")
    private val COROUTINE_START = ClassName("kotlinx.coroutines", "CoroutineStart")
    private val DISPATCHERS = ClassName("kotlinx.coroutines", "Dispatchers")
    private val SUPERVISOR_JOB = ClassName("kotlinx.coroutines", "SupervisorJob")
    private val LAUNCH = MemberName("kotlinx.coroutines", "launch")
    private val SUSPEND_CANCELLABLE_COROUTINE =
        MemberName("kotlinx.coroutines", "suspendCancellableCoroutine")
    private val RESUME_WITH_EXCEPTION = MemberName("kotlin.coroutines", "resumeWithException")

    fun emit(runtimePackage: String, cleanerClass: String? = null): EmittedOutput {
        require(runtimePackage.isNotBlank()) { "runtimePackage must not be blank" }
        val specs = listOf(
            RuntimeBufferEmitter.emitGoException(runtimePackage),
            RuntimeBufferEmitter.emitGoBuffer(runtimePackage),
            emitGoRuntime(runtimePackage, cleanerClass),
        )
        return EmittedOutput(
            files = renderFiles(specs),
            proguard = "-keep class $runtimePackage.** { *; }\n",
        )
    }

    private fun emitGoRuntime(runtimePackage: String, cleanerClass: String?): FileSpec {
        val goRuntime = ClassName(runtimePackage, "GoRuntime")
        val goException = ClassName(runtimePackage, "GoException")
        val callbackDispatcher = goRuntime.nestedClass("CallbackDispatcher")
        val pendingGoCall = goRuntime.nestedClass("PendingGoCall")
        val callbackSlot = goRuntime.nestedClass("CallbackSlot")

        val obj = TypeSpec.objectBuilder("GoRuntime")
            .addProperty(constIntProp("STATUS_OK", 0))
            .addProperty(constIntProp("STATUS_ERROR", 1))
            .addProperty(constIntProp("STATUS_CANCELED", 2))
            .addType(RuntimeCallbacksEmitter.buildCallbackDispatcher())
            .addType(RuntimeCallbacksEmitter.buildNativeBridge())
            .addType(RuntimeCallbacksEmitter.buildPendingGoCall(goException))
            .addType(RuntimeCallbacksEmitter.buildCallbackSlot())
            .addTypes(RuntimeCallbacksEmitter.buildCallbackInterfaces())
            .addProperties(
                buildStateProperties(
                    callbackDispatcher = callbackDispatcher,
                    pendingGoCall = pendingGoCall,
                    callbackSlot = callbackSlot,
                    includeJdkCleaner = cleanerClass == null,
                ),
            )
            .addProperties(RuntimeCallbacksEmitter.buildCallbackInstances(goRuntime))
            .addFunction(buildLoadFun(callbackDispatcher))
            .addFunction(buildRequireLoadedFun())
            .addFunction(buildLoadedLibraryNameFun())
            .addFunction(buildRegisterHandleFun(cleanerClass))
            .addFunction(buildCloneHandleFun(goException))
            .addFunction(buildRequireHandleFun(goException))
            .addFunction(buildInsertKotlinHandleFun())
            .addFunction(buildGetKotlinHandleFun(goException))
            .addFunction(buildCheckSyncErrorFun(goException))
            .addFunction(buildTakeSyncBytesFun())
            .addFunction(buildWriteOutScalarFun())
            .addFunction(buildWriteOutBytesFun())
            .addFunction(buildWriteOutErrorFun())
            .addFunction(buildDirectBufferPointerFun())
            .addFunction(buildAwaitGoCallFun())
            .addFunction(buildLaunchCallbackFun())
            .addFunction(buildCompleteKotlinCallFun())
            .addFunction(buildReadCallbackBytesFun())
            .addFunction(buildTakeRawOutBytesFun())
            .addFunction(buildWriteOutErrorSafeFun())
            .build()

        return fileSpecBuilder(runtimePackage, "GoRuntime")
            .addType(obj)
            .build()
    }

    private fun constIntProp(name: String, value: Int): PropertySpec =
        PropertySpec.builder(name, INT, KModifier.CONST)
            .initializer("%L", value)
            .build()

    private fun buildStateProperties(
        callbackDispatcher: ClassName,
        pendingGoCall: ClassName,
        callbackSlot: ClassName,
        includeJdkCleaner: Boolean,
    ): List<PropertySpec> = buildList {
        add(PropertySpec.builder("loadLock", ANY, KModifier.PRIVATE).initializer("Any()").build())
        add(
            PropertySpec.builder("loadedLibrary", STRING.copy(nullable = true), KModifier.PRIVATE)
                .addAnnotation(Volatile::class)
                .mutable(true)
                .initializer("null")
                .build(),
        )
        add(
            PropertySpec.builder(
                "loadedNativeLib",
                NATIVE_LIBRARY.copy(nullable = true),
                KModifier.PRIVATE,
            )
                .addAnnotation(Volatile::class)
                .mutable(true)
                .initializer("null")
                .build(),
        )
        add(
            PropertySpec.builder(
                "activeDispatcher",
                callbackDispatcher.copy(nullable = true),
                KModifier.PRIVATE,
            )
                .addAnnotation(Volatile::class)
                .mutable(true)
                .initializer("null")
                .build(),
        )
        add(
            PropertySpec.builder("loadingThread", THREAD.copy(nullable = true), KModifier.PRIVATE)
                .mutable(true)
                .initializer("null")
                .build(),
        )
        if (includeJdkCleaner) {
            add(
                PropertySpec.builder("cleaner", CLEANER, KModifier.PRIVATE)
                    .initializer("%T.create()", CLEANER)
                    .build(),
            )
        }
        add(
            PropertySpec.builder("nextCallId", ATOMIC_LONG, KModifier.PRIVATE)
                .initializer("%T(0L)", ATOMIC_LONG)
                .build(),
        )
        add(
            PropertySpec.builder(
                "inFlightGoCalls",
                CONCURRENT_HASH_MAP.parameterizedBy(LONG, pendingGoCall.parameterizedBy(STAR)),
                KModifier.PRIVATE,
            )
                .initializer("%T()", CONCURRENT_HASH_MAP)
                .build(),
        )
        add(
            PropertySpec.builder(
                "inFlightKotlinCalls",
                CONCURRENT_HASH_MAP.parameterizedBy(LONG, callbackSlot),
                KModifier.PRIVATE,
            )
                .initializer("%T()", CONCURRENT_HASH_MAP)
                .build(),
        )
        add(
            PropertySpec.builder("nextKotlinHandle", ATOMIC_LONG, KModifier.PRIVATE)
                .initializer("%T(1L)", ATOMIC_LONG)
                .build(),
        )
        add(
            PropertySpec.builder(
                "kotlinHandles",
                CONCURRENT_HASH_MAP.parameterizedBy(LONG, ANY),
                KModifier.PRIVATE,
            )
                .initializer("%T()", CONCURRENT_HASH_MAP)
                .build(),
        )
        add(
            PropertySpec.builder("callbackScope", COROUTINE_SCOPE, KModifier.PRIVATE)
                .initializer("%T(%T() + %T.Default)", COROUTINE_SCOPE, SUPERVISOR_JOB, DISPATCHERS)
                .build(),
        )
    }

    private fun buildLoadFun(callbackDispatcher: ClassName): FunSpec = FunSpec.builder("load")
        .addParameter("libraryName", STRING)
        .addParameter(
            ParameterSpec.builder("dispatcher", callbackDispatcher.copy(nullable = true))
                .defaultValue("null")
                .build(),
        )
        .returns(NATIVE_LIBRARY)
        .beginControlFlow("require(libraryName.isNotBlank())")
        .addStatement("%S", "Native library name must not be blank")
        .endControlFlow()
        .beginControlFlow("synchronized(loadLock)")
        .addStatement("val current = loadedLibrary")
        .beginControlFlow("if (current == libraryName)")
        .beginControlFlow("if (dispatcher != null && activeDispatcher == null)")
        .addStatement("activeDispatcher = dispatcher")
        .endControlFlow()
        .addStatement("return checkNotNull(loadedNativeLib)")
        .endControlFlow()
        .beginControlFlow("if (current != null)")
        .addStatement(
            "throw %T(\"GoRuntime already loaded native library \\\"\$current\\\"; " +
                "cannot load \\\"\$libraryName\\\" in the same process\")",
            ILLEGAL_STATE_EXCEPTION,
        )
        .endControlFlow()
        .beginControlFlow("if (loadingThread === %T.currentThread())", THREAD)
        .addStatement(
            "throw %T(%S)",
            ILLEGAL_STATE_EXCEPTION,
            "Recursive GoRuntime.load during initialization",
        )
        .endControlFlow()
        .addStatement("loadingThread = %T.currentThread()", THREAD)
        .beginControlFlow("try")
        .addStatement("val lib = %T.getInstance(libraryName)", NATIVE_LIBRARY)
        .addStatement("%T.register(NativeBridge::class.java, lib)", NATIVE)
        .addStatement("activeDispatcher = dispatcher")
        .addStatement("val threadInit = %T(true, false, %S)", CALLBACK_THREAD_INIT, "gobind-cb")
        .addStatement("%T.setCallbackThreadInitializer(onGoCallDoneCb, threadInit)", NATIVE)
        .addStatement("%T.setCallbackThreadInitializer(onCancelKotlinCallCb, threadInit)", NATIVE)
        .addStatement("%T.setCallbackThreadInitializer(onDropKotlinHandleCb, threadInit)", NATIVE)
        .addStatement("%T.setCallbackThreadInitializer(onInvokeKotlinSyncCb, threadInit)", NATIVE)
        .addStatement("%T.setCallbackThreadInitializer(onInvokeKotlinAsyncCb, threadInit)", NATIVE)
        .addStatement(
            "NativeBridge.gobind_init_callbacks(\n" +
                "    %T.getFunctionPointer(onGoCallDoneCb),\n" +
                "    %T.getFunctionPointer(onCancelKotlinCallCb),\n" +
                "    %T.getFunctionPointer(onDropKotlinHandleCb),\n" +
                "    %T.getFunctionPointer(onInvokeKotlinSyncCb),\n" +
                "    %T.getFunctionPointer(onInvokeKotlinAsyncCb),\n" +
                ")",
            CALLBACK_REFERENCE,
            CALLBACK_REFERENCE,
            CALLBACK_REFERENCE,
            CALLBACK_REFERENCE,
            CALLBACK_REFERENCE,
        )
        .addStatement("loadedNativeLib = lib")
        .addStatement("loadedLibrary = libraryName")
        .addStatement("return lib")
        .nextControlFlow("catch (t: Throwable)")
        .addStatement("activeDispatcher = null")
        .addStatement("throw t")
        .nextControlFlow("finally")
        .addStatement("loadingThread = null")
        .endControlFlow()
        .endControlFlow()
        .build()

    private fun buildRequireLoadedFun(): FunSpec = FunSpec.builder("requireLoaded")
        .beginControlFlow("check(loadedLibrary != null)")
        .addStatement("%S", "GoRuntime native library has not been loaded")
        .endControlFlow()
        .build()

    private fun buildLoadedLibraryNameFun(): FunSpec = FunSpec.builder("loadedLibraryName")
        .returns(STRING.copy(nullable = true))
        .addStatement("return loadedLibrary")
        .build()

    private fun buildRegisterHandleFun(cleanerClass: String?): FunSpec {
        val builder = FunSpec.builder("registerHandle")
            .addParameter("target", ANY)
            .addParameter("handleRef", ATOMIC_LONG)
            .returns(RUNNABLE)
            .beginControlFlow("val action = %T", RUNNABLE)
            .addStatement("val h = handleRef.getAndSet(0L)")
            .beginControlFlow("if (h != 0L)")
            .addStatement("NativeBridge.gobind_release_handle(h)")
            .endControlFlow()
            .endControlFlow()
        if (cleanerClass != null) {
            val cleanerType = ClassName.bestGuess(cleanerClass)
            builder.addStatement("val cleanable = %T.register(target, action)", cleanerType)
        } else {
            builder.addStatement("val cleanable = cleaner.register(target, action)")
        }
        return builder
            .addStatement("return %T { cleanable.clean() }", RUNNABLE)
            .build()
    }

    private fun buildCloneHandleFun(goException: ClassName): FunSpec =
        FunSpec.builder("cloneHandle")
            .addParameter("handle", LONG)
            .returns(LONG)
            .addStatement("val cloned = NativeBridge.gobind_clone_handle(handle)")
            .beginControlFlow("if (cloned == 0L)")
            .addStatement("throw %T(%S)", goException, "Go handle is closed")
            .endControlFlow()
            .addStatement("return cloned")
            .build()

    private fun buildRequireHandleFun(goException: ClassName): FunSpec =
        FunSpec.builder("requireHandle")
            .addParameter("handle", LONG)
            .returns(LONG)
            .beginControlFlow("if (handle == 0L)")
            .addStatement("throw %T(%S)", goException, "nil handle returned")
            .endControlFlow()
            .addStatement("return handle")
            .build()

    private fun buildInsertKotlinHandleFun(): FunSpec = FunSpec.builder("insertKotlinHandle")
        .addParameter("obj", ANY)
        .returns(LONG)
        .addStatement("val id = nextKotlinHandle.getAndIncrement()")
        .addStatement("kotlinHandles[id] = obj")
        .addStatement("return id")
        .build()

    private fun buildGetKotlinHandleFun(goException: ClassName): FunSpec {
        val tVar = TypeVariableName("T", ANY)
        return FunSpec.builder("getKotlinHandle")
            .addTypeVariable(tVar)
            .addParameter("id", LONG)
            .addParameter("cls", JAVA_CLASS.parameterizedBy(tVar))
            .returns(tVar)
            .addStatement(
                "val obj = kotlinHandles[id] ?: throw %T(\"Unknown Kotlin handle: \$id\")",
                goException,
            )
            .beginControlFlow("if (!cls.isInstance(obj))")
            .addStatement(
                "throw %T(\"Kotlin handle \$id is \${obj.javaClass.name}, expected \${cls.name}\")",
                goException,
            )
            .endControlFlow()
            .addStatement(
                "return cls.cast(obj) ?: throw %T(\"Unknown Kotlin handle: \$id\")",
                goException,
            )
            .build()
    }

    private fun buildCheckSyncErrorFun(goException: ClassName): FunSpec =
        FunSpec.builder("checkSyncError")
            .addParameter("out3", LONG_ARRAY)
            .addStatement("val status = out3[0].toInt()")
            .addStatement("if (status == STATUS_OK) return")
            .addStatement("val msg = takeRawOutBytes(out3).toString(Charsets.UTF_8)")
            .beginControlFlow("if (status == STATUS_CANCELED)")
            .addStatement("throw %T(msg)", CANCELLATION_EXCEPTION)
            .endControlFlow()
            .addStatement("throw %T(msg)", goException)
            .build()

    private fun buildTakeSyncBytesFun(): FunSpec = FunSpec.builder("takeSyncBytes")
        .addParameter("out3", LONG_ARRAY)
        .returns(BYTE_ARRAY)
        .addStatement("checkSyncError(out3)")
        .addStatement("return takeRawOutBytes(out3)")
        .build()

    private fun buildWriteOutScalarFun(): FunSpec = FunSpec.builder("writeOutScalar")
        .addParameter("out3", POINTER)
        .addParameter("value", LONG)
        .addStatement("out3.setLong(0L, STATUS_OK.toLong())")
        .addStatement("out3.setLong(8L, value)")
        .addStatement("out3.setLong(16L, 0L)")
        .build()

    private fun buildWriteOutBytesFun(): FunSpec = FunSpec.builder("writeOutBytes")
        .addParameter("out3", POINTER)
        .addParameter("status", INT)
        .addParameter("bytes", BYTE_ARRAY)
        .beginControlFlow("if (bytes.isEmpty())")
        .addStatement("out3.setLong(0L, status.toLong())")
        .addStatement("out3.setLong(8L, 0L)")
        .addStatement("out3.setLong(16L, 0L)")
        .addStatement("return")
        .endControlFlow()
        .addStatement(
            "val ptr = NativeBridge.gobind_alloc(bytes.size) " +
                "?: throw %T(\"gobind_alloc(\${bytes.size}) returned null\")",
            OUT_OF_MEMORY_ERROR,
        )
        .addStatement("ptr.write(0L, bytes, 0, bytes.size)")
        .addStatement("out3.setLong(0L, status.toLong())")
        .addStatement("out3.setLong(8L, %T.nativeValue(ptr))", POINTER)
        .addStatement("out3.setLong(16L, bytes.size.toLong())")
        .build()

    private fun buildWriteOutErrorFun(): FunSpec = FunSpec.builder("writeOutError")
        .addParameter("out3", POINTER)
        .addParameter("status", INT)
        .addParameter("message", STRING)
        .addStatement("writeOutBytes(out3, status, message.toByteArray(Charsets.UTF_8))")
        .build()

    private fun buildDirectBufferPointerFun(): FunSpec = FunSpec.builder("directBufferPointer")
        .addParameter("buf", BYTE_BUFFER)
        .addParameter("paramName", STRING)
        .returns(PAIR.parameterizedBy(POINTER.copy(nullable = true), INT))
        .addStatement(
            "require(buf.isDirect) { \"Parameter \$paramName must be a direct ByteBuffer\" }",
        )
        .addStatement(
            "require(!buf.isReadOnly) { \"Parameter \$paramName must be a writable direct ByteBuffer\" }",
        )
        .addStatement("val len = buf.remaining()")
        .addStatement("if (len == 0) return null to 0")
        .addStatement(
            "val ptr = %T.getDirectBufferPointer(buf).share(buf.position().toLong())",
            NATIVE,
        )
        .addStatement("return ptr to len")
        .build()

    private fun buildAwaitGoCallFun(): FunSpec {
        val tVar = TypeVariableName("T")
        val decodeType = LambdaTypeName.get(parameters = arrayOf(BYTE_ARRAY), returnType = tVar)
        val onCancelType = LambdaTypeName.get(parameters = arrayOf(tVar), returnType = UNIT)
            .copy(nullable = true)
        val startType =
            LambdaTypeName.get(parameters = arrayOf(LONG, LONG_ARRAY), returnType = UNIT)
        return FunSpec.builder("awaitGoCall")
            .addModifiers(KModifier.SUSPEND)
            .addTypeVariable(tVar)
            .addParameter("decode", decodeType)
            .addParameter(
                ParameterSpec.builder("onCancelValue", onCancelType)
                    .defaultValue("null")
                    .build(),
            )
            .addParameter("start", startType)
            .returns(tVar)
            .addStatement("requireLoaded()")
            .beginControlFlow("return %M { cont ->", SUSPEND_CANCELLABLE_COROUTINE)
            .addStatement("val callId = nextCallId.incrementAndGet()")
            .addStatement("val slot = PendingGoCall(cont, decode, onCancelValue)")
            .addStatement("inFlightGoCalls[callId] = slot")
            .addStatement("val out3 = LongArray(3)")
            .beginControlFlow("try")
            .addStatement("start(callId, out3)")
            .addStatement("checkSyncError(out3)")
            .nextControlFlow("catch (t: Throwable)")
            .addStatement("inFlightGoCalls.remove(callId, slot)")
            .addStatement("if (cont.isActive) cont.%M(t)", RESUME_WITH_EXCEPTION)
            .addStatement("return@suspendCancellableCoroutine")
            .endControlFlow()
            .beginControlFlow("cont.invokeOnCancellation")
            .addStatement("NativeBridge.gobind_cancel_go_call(callId)")
            .endControlFlow()
            .endControlFlow()
            .build()
    }

    private fun buildLaunchCallbackFun(): FunSpec {
        val blockType = LambdaTypeName.get(returnType = BYTE_ARRAY).copy(suspending = true)
        return FunSpec.builder("launchCallback")
            .addParameter("cbId", LONG)
            .addParameter("block", blockType)
            .addStatement("val slot = CallbackSlot()")
            .addStatement("inFlightKotlinCalls[cbId] = slot")
            .beginControlFlow(
                "val job = callbackScope.%M(start = %T.UNDISPATCHED)",
                LAUNCH,
                COROUTINE_START,
            )
            .beginControlFlow("try")
            .addStatement("val payload = block()")
            .addStatement("completeKotlinCall(cbId, STATUS_OK, payload)")
            .nextControlFlow("catch (e: %T)", CANCELLATION_EXCEPTION)
            .addStatement(
                "completeKotlinCall(cbId, STATUS_CANCELED, " +
                    "(e.message ?: %S).toByteArray(Charsets.UTF_8))",
                "canceled",
            )
            .nextControlFlow("catch (t: Throwable)")
            .addStatement(
                "completeKotlinCall(cbId, STATUS_ERROR, " +
                    "(t.message ?: t.javaClass.name).toByteArray(Charsets.UTF_8))",
            )
            .nextControlFlow("finally")
            .addStatement("inFlightKotlinCalls.remove(cbId, slot)")
            .endControlFlow()
            .endControlFlow()
            .addStatement("slot.attachJob(job)")
            .build()
    }

    private fun buildCompleteKotlinCallFun(): FunSpec = FunSpec.builder("completeKotlinCall")
        .addModifiers(KModifier.PRIVATE)
        .addParameter("cbId", LONG)
        .addParameter("status", INT)
        .addParameter("bytes", BYTE_ARRAY)
        .addStatement(
            "NativeBridge.gobind_complete_kotlin_call(cbId, status, " +
                "if (bytes.isEmpty()) null else bytes, bytes.size)",
        )
        .build()

    private fun buildReadCallbackBytesFun(): FunSpec = FunSpec.builder("readCallbackBytes")
        .addModifiers(KModifier.PRIVATE)
        .addParameter("dataPtr", POINTER.copy(nullable = true))
        .addParameter("dataLen", INT)
        .returns(BYTE_ARRAY)
        .addStatement("if (dataPtr == null || dataLen <= 0) return ByteArray(0)")
        .addStatement("return dataPtr.getByteArray(0L, dataLen)")
        .build()

    private fun buildTakeRawOutBytesFun(): FunSpec = FunSpec.builder("takeRawOutBytes")
        .addModifiers(KModifier.PRIVATE)
        .addParameter("out3", LONG_ARRAY)
        .returns(BYTE_ARRAY)
        .addStatement("val ptr = out3[1]")
        .addStatement("val len = out3[2].toInt()")
        .addStatement("if (ptr == 0L) return ByteArray(0)")
        .addStatement("val nativePtr = %T(ptr)", POINTER)
        .addCode(
            CodeBlock.builder()
                .beginControlFlow("return try")
                .addStatement("if (len <= 0) ByteArray(0) else nativePtr.getByteArray(0L, len)")
                .nextControlFlow("finally")
                .addStatement("NativeBridge.gobind_free(nativePtr)")
                .endControlFlow()
                .build(),
        )
        .build()

    private fun buildWriteOutErrorSafeFun(): FunSpec = FunSpec.builder("writeOutErrorSafe")
        .addModifiers(KModifier.PRIVATE)
        .addParameter("out3", POINTER)
        .addParameter("status", INT)
        .addParameter("message", STRING)
        .beginControlFlow("try")
        .addStatement("writeOutError(out3, status, message)")
        .nextControlFlow("catch (_: Throwable)")
        .addStatement("out3.setLong(0L, status.toLong())")
        .addStatement("out3.setLong(8L, 0L)")
        .addStatement("out3.setLong(16L, 0L)")
        .endControlFlow()
        .build()
}

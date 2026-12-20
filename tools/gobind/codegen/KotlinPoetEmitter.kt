package buildtools.gobind.codegen

import buildtools.gobind.codegen.KotlinEmitterHelpers.ATOMIC_LONG
import buildtools.gobind.codegen.KotlinEmitterHelpers.AUTO_CLOSEABLE
import buildtools.gobind.codegen.KotlinEmitterHelpers.EmittedOutput
import buildtools.gobind.codegen.KotlinEmitterHelpers.ModuleIndex
import buildtools.gobind.codegen.KotlinEmitterHelpers.RUNNABLE
import buildtools.gobind.codegen.KotlinEmitterHelpers.buildProguardRules
import buildtools.gobind.codegen.KotlinEmitterHelpers.buildRecordEquals
import buildtools.gobind.codegen.KotlinEmitterHelpers.buildRecordHashCode
import buildtools.gobind.codegen.KotlinEmitterHelpers.decodeBufferExpr
import buildtools.gobind.codegen.KotlinEmitterHelpers.encodeBufferValue
import buildtools.gobind.codegen.KotlinEmitterHelpers.encodedSizeExpr
import buildtools.gobind.codegen.KotlinEmitterHelpers.fileSpecBuilder
import buildtools.gobind.codegen.KotlinEmitterHelpers.functionsFileName
import buildtools.gobind.codegen.KotlinEmitterHelpers.gobindNativeClass
import buildtools.gobind.codegen.KotlinEmitterHelpers.hasNativeMethods
import buildtools.gobind.codegen.KotlinEmitterHelpers.isByteArrayField
import buildtools.gobind.codegen.KotlinEmitterHelpers.renderFiles
import buildtools.gobind.codegen.KotlinEmitterHelpers.sanitizeKdoc
import buildtools.gobind.codegen.KotlinEmitterHelpers.sumEncodedSizeExpr
import buildtools.gobind.ir.Handle
import buildtools.gobind.ir.Interface
import buildtools.gobind.ir.Module
import buildtools.gobind.ir.Package
import buildtools.gobind.ir.Record
import com.squareup.kotlinpoet.ANY
import com.squareup.kotlinpoet.AnnotationSpec
import com.squareup.kotlinpoet.BOOLEAN
import com.squareup.kotlinpoet.ClassName
import com.squareup.kotlinpoet.CodeBlock
import com.squareup.kotlinpoet.FileSpec
import com.squareup.kotlinpoet.FunSpec
import com.squareup.kotlinpoet.INT
import com.squareup.kotlinpoet.KModifier
import com.squareup.kotlinpoet.LONG
import com.squareup.kotlinpoet.PropertySpec
import com.squareup.kotlinpoet.STRING
import com.squareup.kotlinpoet.TypeSpec

/** Emits pure-Kotlin JNA Direct Mapping bindings from a `gobind.ir.Module`. */
object KotlinPoetEmitter {
    fun emit(module: Module): EmittedOutput {
        val index = ModuleIndex(module)
        val specs = ArrayList<FileSpec>()
        specs += CallbackModuleEmitter.emitGobindModule(index)
        for (pkg in module.packagesList) {
            for (rec in pkg.recordsList) {
                specs += emitRecord(index, pkg, rec)
            }
            for (handle in pkg.handlesList) {
                specs += emitHandle(index, pkg, handle)
            }
            for (iface in pkg.interfacesList) {
                specs += emitInterface(index, pkg, iface)
            }
            if (pkg.functionsCount > 0) {
                specs += emitTopLevelFunctions(index, pkg)
            }
            if (hasNativeMethods(pkg)) {
                specs += NativeCallEmitter.emitGobindNative(index, pkg)
            }
        }
        return EmittedOutput(
            files = renderFiles(specs),
            proguard = buildProguardRules(module),
        )
    }

    private fun emitRecord(index: ModuleIndex, pkg: Package, rec: Record): FileSpec {
        val className = ClassName(pkg.kotlinPackage, rec.goName)
        val typeSpec = if (rec.fieldsList.isEmpty()) {
            buildEmptyRecordType(index, rec, className)
        } else {
            buildDataRecordType(index, rec, className)
        }
        return fileSpecBuilder(pkg.kotlinPackage, rec.goName)
            .addType(typeSpec)
            .build()
    }

    private fun buildEmptyRecordType(
        index: ModuleIndex,
        rec: Record,
        className: ClassName,
    ): TypeSpec {
        val suppressUnused = AnnotationSpec.builder(Suppress::class)
            .addMember("%S", "UNUSED_PARAMETER")
            .build()
        val typeBuilder = TypeSpec.classBuilder(rec.goName)
        if (rec.doc.isNotBlank()) {
            typeBuilder.addKdoc("%L\n", sanitizeKdoc(rec.doc))
        }
        return typeBuilder
            .addFunction(
                FunSpec.builder("encodedSize")
                    .addModifiers(KModifier.INTERNAL)
                    .returns(INT)
                    .addStatement("return 0")
                    .build(),
            )
            .addFunction(
                FunSpec.builder("encodeTo")
                    .addModifiers(KModifier.INTERNAL)
                    .addAnnotation(suppressUnused)
                    .addParameter("writer", index.goBufferWriter)
                    .build(),
            )
            .addFunction(
                FunSpec.builder("equals")
                    .addModifiers(KModifier.OVERRIDE)
                    .addParameter("other", ANY.copy(nullable = true))
                    .returns(BOOLEAN)
                    .addStatement("return other is %T", className)
                    .build(),
            )
            .addFunction(
                FunSpec.builder("hashCode")
                    .addModifiers(KModifier.OVERRIDE)
                    .returns(INT)
                    .addStatement("return javaClass.hashCode()")
                    .build(),
            )
            .addFunction(
                FunSpec.builder("toString")
                    .addModifiers(KModifier.OVERRIDE)
                    .returns(STRING)
                    .addStatement("return %S", "${rec.goName}()")
                    .build(),
            )
            .addType(
                TypeSpec.companionObjectBuilder()
                    .addFunction(
                        FunSpec.builder("decodeFrom")
                            .addModifiers(KModifier.INTERNAL)
                            .addAnnotation(suppressUnused)
                            .addParameter("reader", index.goBufferReader)
                            .returns(className)
                            .addStatement("return %T()", className)
                            .build(),
                    )
                    .build(),
            )
            .build()
    }

    private fun buildDataRecordType(
        index: ModuleIndex,
        rec: Record,
        className: ClassName,
    ): TypeSpec {
        val typeBuilder = TypeSpec.classBuilder(rec.goName)
            .addModifiers(KModifier.DATA)
        if (rec.doc.isNotBlank()) {
            typeBuilder.addKdoc("%L\n", sanitizeKdoc(rec.doc))
        }
        val ctor = FunSpec.constructorBuilder()
        val encodeBuilder = FunSpec.builder("encodeTo")
            .addModifiers(KModifier.INTERNAL)
            .addParameter("writer", index.goBufferWriter)
        val sizeTerms = ArrayList<CodeBlock>(rec.fieldsCount)
        val decodeArgs = ArrayList<CodeBlock>(rec.fieldsCount)
        val readerExpr = CodeBlock.of("reader")

        for (field in rec.fieldsList) {
            val fieldType = index.kotlinType(field.type)
            ctor.addParameter(field.kotlinName, fieldType)
            val prop = PropertySpec.builder(field.kotlinName, fieldType)
                .initializer("%N", field.kotlinName)
            if (field.doc.isNotBlank()) {
                prop.addKdoc("%L\n", sanitizeKdoc(field.doc))
            }
            typeBuilder.addProperty(prop.build())
            val fieldRef = CodeBlock.of("this.%N", field.kotlinName)
            sizeTerms += encodedSizeExpr(fieldRef, field.type, index)
            encodeBuilder.addCode(
                encodeBufferValue(
                    writerName = "writer",
                    valueCode = fieldRef,
                    ref = field.type,
                    index = index,
                    cloneHandle = false,
                ),
            )
            decodeArgs += CodeBlock.of(
                "%N = %L",
                field.kotlinName,
                decodeBufferExpr(readerExpr, field.type, index),
            )
        }

        val encodedSizeFun = FunSpec.builder("encodedSize")
            .addModifiers(KModifier.INTERNAL)
            .returns(INT)
            .addStatement("return %L", sumEncodedSizeExpr(sizeTerms))
            .build()

        typeBuilder.primaryConstructor(ctor.build())
        typeBuilder.addFunction(encodedSizeFun)
        typeBuilder.addFunction(encodeBuilder.build())
        if (rec.fieldsList.any { isByteArrayField(it.type) }) {
            typeBuilder.addFunction(buildRecordEquals(rec, className))
            typeBuilder.addFunction(buildRecordHashCode(rec))
        }
        typeBuilder.addType(
            TypeSpec.companionObjectBuilder()
                .addFunction(buildRecordDecodeFun(index, className, decodeArgs))
                .build(),
        )
        return typeBuilder.build()
    }

    private fun buildRecordDecodeFun(
        index: ModuleIndex,
        className: ClassName,
        decodeArgs: List<CodeBlock>,
    ): FunSpec = FunSpec.builder("decodeFrom")
        .addModifiers(KModifier.INTERNAL)
        .addParameter("reader", index.goBufferReader)
        .returns(className)
        .addCode(
            CodeBlock.builder()
                .add("return %T(\n", className)
                .indent()
                .apply {
                    for (arg in decodeArgs) {
                        add("%L,\n", arg)
                    }
                }
                .unindent()
                .add(")\n")
                .build(),
        )
        .build()

    private fun emitHandle(index: ModuleIndex, pkg: Package, handle: Handle): FileSpec {
        val typeBuilder = TypeSpec.classBuilder(handle.goName)
            .addSuperinterface(AUTO_CLOSEABLE)
            .primaryConstructor(
                FunSpec.constructorBuilder()
                    .addModifiers(KModifier.INTERNAL)
                    .addParameter("handle", LONG)
                    .build(),
            )
            .addProperty(
                PropertySpec.builder("handleRef", ATOMIC_LONG, KModifier.PRIVATE)
                    .initializer("%T(handle)", ATOMIC_LONG)
                    .build(),
            )
            .addProperty(
                PropertySpec.builder("cleanable", RUNNABLE, KModifier.PRIVATE)
                    .initializer("%T.registerHandle(this, handleRef)", index.goRuntime)
                    .build(),
            )
            .addFunction(
                FunSpec.builder("close")
                    .addModifiers(KModifier.OVERRIDE)
                    .addStatement("cleanable.run()")
                    .build(),
            )
            .addFunction(buildBorrowHandleFun(handle.goName, KModifier.INTERNAL, index.goException))

        if (handle.doc.isNotBlank()) {
            typeBuilder.addKdoc("%L\n", sanitizeKdoc(handle.doc))
        }
        val nativeClass = gobindNativeClass(pkg)
        for (method in handle.methodsList) {
            typeBuilder.addFunction(
                NativeCallEmitter.buildNativeCallableFun(
                    index = index,
                    fn = method,
                    nativeClass = nativeClass,
                    hasReceiver = true,
                    isOverride = false,
                ),
            )
        }
        return fileSpecBuilder(pkg.kotlinPackage, handle.goName)
            .addType(typeBuilder.build())
            .build()
    }

    private fun emitInterface(index: ModuleIndex, pkg: Package, iface: Interface): FileSpec {
        val ifaceBuilder = TypeSpec.interfaceBuilder(iface.goName)
        if (iface.doc.isNotBlank()) {
            ifaceBuilder.addKdoc("%L\n", sanitizeKdoc(iface.doc))
        }
        for (emb in iface.embeddedList) {
            ifaceBuilder.addSuperinterface(index.iface(emb).className)
        }
        for (method in iface.methodsList) {
            val fnBuilder = FunSpec.builder(method.kotlinName)
                .addModifiers(KModifier.ABSTRACT)
            if (method.hasContext) {
                fnBuilder.addModifiers(KModifier.SUSPEND)
            }
            if (method.doc.isNotBlank()) {
                fnBuilder.addKdoc("%L\n", sanitizeKdoc(method.doc))
            }
            for (param in method.paramsList) {
                fnBuilder.addParameter(param.kotlinName, index.kotlinType(param.type))
            }
            if (method.hasReturnType()) {
                fnBuilder.returns(index.kotlinType(method.returnType))
            }
            ifaceBuilder.addFunction(fnBuilder.build())
        }

        val fileBuilder = fileSpecBuilder(pkg.kotlinPackage, iface.goName)
            .addType(ifaceBuilder.build())
        if (iface.usedGoToKotlin) {
            fileBuilder.addType(buildGoProxyType(index, pkg, iface))
        }
        return fileBuilder.build()
    }

    private fun buildGoProxyType(index: ModuleIndex, pkg: Package, iface: Interface): TypeSpec {
        val ifaceClass = ClassName(pkg.kotlinPackage, iface.goName)
        val proxyBuilder = TypeSpec.classBuilder("${iface.goName}GoProxy")
            .addModifiers(KModifier.INTERNAL)
            .addSuperinterface(ifaceClass)
            .addSuperinterface(AUTO_CLOSEABLE)
            .primaryConstructor(
                FunSpec.constructorBuilder()
                    .addModifiers(KModifier.INTERNAL)
                    .addParameter("handle", LONG)
                    .build(),
            )
            .addProperty(
                PropertySpec.builder("handleRef", ATOMIC_LONG, KModifier.PRIVATE)
                    .initializer("%T(handle)", ATOMIC_LONG)
                    .build(),
            )
            .addProperty(
                PropertySpec.builder("cleanable", RUNNABLE, KModifier.PRIVATE)
                    .initializer("%T.registerHandle(this, handleRef)", index.goRuntime)
                    .build(),
            )
            .addFunction(
                FunSpec.builder("close")
                    .addModifiers(KModifier.OVERRIDE)
                    .addStatement("cleanable.run()")
                    .build(),
            )

        val methods = index.collectTransitiveInterfaceMethods(pkg, iface)
        if (methods.isNotEmpty()) {
            proxyBuilder.addFunction(
                buildBorrowHandleFun(iface.goName, KModifier.PRIVATE, index.goException),
            )
            for (owned in methods) {
                proxyBuilder.addFunction(
                    NativeCallEmitter.buildNativeCallableFun(
                        index = index,
                        fn = owned.method,
                        nativeClass = gobindNativeClass(owned.ownerPkg),
                        hasReceiver = true,
                        isOverride = true,
                    ),
                )
            }
        }
        return proxyBuilder.build()
    }

    private fun buildBorrowHandleFun(
        typeName: String,
        visibility: KModifier,
        goException: ClassName,
    ): FunSpec = FunSpec.builder("borrowHandle")
        .addModifiers(visibility)
        .returns(LONG)
        .addStatement("val h = handleRef.get()")
        .beginControlFlow("if (h == 0L)")
        .addStatement("throw %T(%S)", goException, "$typeName handle is closed")
        .endControlFlow()
        .addStatement("return h")
        .build()

    private fun emitTopLevelFunctions(index: ModuleIndex, pkg: Package): FileSpec {
        val fileBuilder = fileSpecBuilder(pkg.kotlinPackage, functionsFileName(pkg))
        val nativeClass = gobindNativeClass(pkg)
        for (fn in pkg.functionsList) {
            fileBuilder.addFunction(
                NativeCallEmitter.buildNativeCallableFun(
                    index = index,
                    fn = fn,
                    nativeClass = nativeClass,
                    hasReceiver = false,
                    isOverride = false,
                ),
            )
        }
        return fileBuilder.build()
    }
}

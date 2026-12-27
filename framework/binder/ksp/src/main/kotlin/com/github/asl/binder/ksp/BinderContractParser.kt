package com.github.asl.binder.ksp

import com.github.asl.binder.annotations.BinderService
import com.github.asl.binder.annotations.Oneway
import com.github.asl.binder.ksp.BinderContractModel.ArrayType
import com.github.asl.binder.ksp.BinderContractModel.BinderServiceType
import com.github.asl.binder.ksp.BinderContractModel.ByteArrayType
import com.github.asl.binder.ksp.BinderContractModel.CodecType
import com.github.asl.binder.ksp.BinderContractModel.IBinderType
import com.github.asl.binder.ksp.BinderContractModel.ListType
import com.github.asl.binder.ksp.BinderContractModel.MethodKind
import com.github.asl.binder.ksp.BinderContractModel.MethodSpec
import com.github.asl.binder.ksp.BinderContractModel.ParamSpec
import com.github.asl.binder.ksp.BinderContractModel.ParcelableType
import com.github.asl.binder.ksp.BinderContractModel.PrimitiveKind
import com.github.asl.binder.ksp.BinderContractModel.PrimitiveType
import com.github.asl.binder.ksp.BinderContractModel.ServiceSpec
import com.github.asl.binder.ksp.BinderContractModel.StringType
import com.github.asl.binder.ksp.BinderContractModel.UnitType
import com.google.devtools.ksp.getDeclaredFunctions
import com.google.devtools.ksp.getDeclaredProperties
import com.google.devtools.ksp.processing.KSPLogger
import com.google.devtools.ksp.symbol.ClassKind
import com.google.devtools.ksp.symbol.KSAnnotated
import com.google.devtools.ksp.symbol.KSClassDeclaration
import com.google.devtools.ksp.symbol.KSFile
import com.google.devtools.ksp.symbol.KSFunctionDeclaration
import com.google.devtools.ksp.symbol.KSNode
import com.google.devtools.ksp.symbol.KSType
import com.google.devtools.ksp.symbol.Modifier
import com.squareup.kotlinpoet.ClassName
import com.squareup.kotlinpoet.ksp.toClassName

internal class BinderContractParser(private val logger: KSPLogger) {
    fun parse(decl: KSClassDeclaration): ServiceSpec? {
        if (decl.typeParameters.isNotEmpty()) {
            logger.error("@BinderService interfaces cannot have type parameters", decl)
            return null
        }
        val pkg = decl.packageName.asString()
        val className = decl.toClassName()
        val simpleName = className.simpleNames.joinToString(".")
        val descriptor = decl.qualifiedName?.asString() ?: "$pkg.$simpleName"
        val binderClassName = binderClassNameOf(decl)
        val isInternal = Modifier.INTERNAL in decl.modifiers
        val dependencies = linkedSetOf<KSFile>()
        decl.containingFile?.let(dependencies::add)

        var valid = true
        for (prop in decl.getDeclaredProperties()) {
            logger.error(
                "Properties are not supported in @BinderService interfaces: " +
                    "'${prop.simpleName.asString()}'",
                prop,
            )
            valid = false
        }
        for (fn in decl.getAllFunctions()) {
            val methodName = fn.simpleName.asString()
            if (methodName in IGNORED_METHODS) continue
            val owner = fn.parentDeclaration
            if (owner != decl && owner?.qualifiedName?.asString() != "kotlin.Any") {
                logger.error(
                    "Inherited method '$methodName' is not supported in @BinderService interfaces",
                    decl,
                )
                valid = false
            }
        }

        val methods = mutableListOf<MethodSpec>()
        val seenNames = mutableSetOf<String>()
        for (fn in decl.getDeclaredFunctions()) {
            val methodName = fn.simpleName.asString()
            if (methodName in IGNORED_METHODS) continue
            if (!seenNames.add(methodName)) {
                logger.error(
                    "Overloaded method '$methodName' is not supported in @BinderService",
                    fn,
                )
                valid = false
                continue
            }
            val parsed = parseMethod(fn, methods.size, dependencies)
            if (parsed == null) {
                valid = false
                continue
            }
            methods.add(parsed)
        }
        if (!valid) return null
        if (methods.isEmpty()) {
            logger.error("@BinderService interface must declare at least one method", decl)
            return null
        }
        return ServiceSpec(
            pkg = pkg,
            simpleName = simpleName,
            descriptor = descriptor,
            className = className,
            binderClassName = binderClassName,
            isInternal = isInternal,
            methods = methods,
            dependencies = dependencies,
        )
    }

    private fun parseMethod(
        fn: KSFunctionDeclaration,
        txOffset: Int,
        dependencies: MutableSet<KSFile>,
    ): MethodSpec? {
        if (fn.typeParameters.isNotEmpty()) {
            logger.error("Type parameters are not supported on @BinderService methods", fn)
            return null
        }
        if (fn.extensionReceiver != null) {
            logger.error("Extension receivers are not supported on @BinderService methods", fn)
            return null
        }
        val isSuspend = Modifier.SUSPEND in fn.modifiers
        val isOneway = fn.hasAnnotation(Oneway::class.java.name)
        if (isSuspend && isOneway) {
            logger.error("@Oneway cannot be combined with suspend", fn)
            return null
        }
        val rawReturn = fn.returnType?.resolve()
        if (rawReturn == null || rawReturn.isError) {
            logger.error("Unresolved return type on @BinderService method", fn)
            return null
        }
        val returnCodec = resolveCodecType(rawReturn, allowUnit = true, site = fn, dependencies)
            ?: return null
        if (isOneway && returnCodec !is UnitType) {
            logger.error("@Oneway methods must return Unit", fn)
            return null
        }
        if (isSuspend && rawReturn.declaration is KSClassDeclaration) {
            val returnDecl = rawReturn.declaration as KSClassDeclaration
            if (holdsFileDescriptor(rawReturn) && !isSubtypeOf(returnDecl, CLOSEABLE_FQCN)) {
                val fq = returnDecl.qualifiedName?.asString()
                logger.error(
                    "suspend @BinderService return type '$fq' holds ParcelFileDescriptor " +
                        "and must implement java.io.Closeable",
                    fn,
                )
                return null
            }
        }

        val params = mutableListOf<ParamSpec>()
        for (param in fn.parameters) {
            if (param.isVararg) {
                logger.error("vararg parameters are not supported in @BinderService methods", param)
                return null
            }
            val name = param.name?.asString()
            if (name == null) {
                logger.error("Unnamed parameter in @BinderService method", param)
                return null
            }
            val resolved = param.type.resolve()
            if (resolved.isError) {
                logger.error("Unresolved parameter type for '$name'", param)
                return null
            }
            val codec = resolveCodecType(resolved, allowUnit = false, site = param, dependencies)
                ?: return null
            params.add(ParamSpec(name, codec))
        }

        val kind = when {
            isSuspend -> MethodKind.SUSPEND
            isOneway -> MethodKind.ONEWAY
            else -> MethodKind.SYNC
        }
        return MethodSpec(
            name = fn.simpleName.asString(),
            txOffset = txOffset,
            kind = kind,
            params = params,
            returnType = returnCodec,
        )
    }

    private fun resolveCodecType(
        type: KSType,
        allowUnit: Boolean,
        site: KSNode,
        dependencies: MutableSet<KSFile>,
    ): CodecType? {
        val decl = type.declaration as? KSClassDeclaration
        if (decl == null) {
            logger.error("Unsupported non-class type '$type' in @BinderService", site)
            return null
        }
        val fqName = decl.qualifiedName?.asString().orEmpty()
        val nullable = type.isMarkedNullable

        if (fqName == "kotlin.Unit") {
            if (!allowUnit || nullable) {
                logger.error("Unit is only supported as a non-null return type", site)
                return null
            }
            return UnitType
        }
        val primitive = PRIMITIVE_MAP[fqName]
        if (primitive != null) {
            return PrimitiveType(primitive, nullable)
        }
        return when (fqName) {
            "kotlin.String" -> StringType(nullable)

            "kotlin.ByteArray" -> ByteArrayType(nullable)

            "android.os.IBinder" -> IBinderType(nullable)

            "kotlin.collections.List" -> {
                val elemType = type.arguments.firstOrNull()?.type?.resolve()
                if (elemType == null) {
                    logger.error("List requires an explicit element type argument", site)
                    return null
                }
                val elemCodec = resolveCodecType(
                    elemType,
                    allowUnit = false,
                    site = site,
                    dependencies = dependencies,
                ) ?: return null
                ListType(elemCodec, nullable)
            }

            "kotlin.Array" -> {
                val elemType = type.arguments.firstOrNull()?.type?.resolve()
                if (elemType == null) {
                    logger.error("Array requires an explicit element type argument", site)
                    return null
                }
                val elemCodec = resolveCodecType(
                    elemType,
                    allowUnit = false,
                    site = site,
                    dependencies = dependencies,
                ) ?: return null
                ArrayType(elemCodec, nullable)
            }

            else -> resolveClassCodec(decl, nullable, site, dependencies)
        }
    }

    private fun resolveClassCodec(
        decl: KSClassDeclaration,
        nullable: Boolean,
        site: KSNode,
        dependencies: MutableSet<KSFile>,
    ): CodecType? {
        if (decl.classKind == ClassKind.INTERFACE &&
            decl.hasAnnotation(BinderService::class.java.name)
        ) {
            decl.containingFile?.let(dependencies::add)
            val hasSuspend = decl.getDeclaredFunctions().any { Modifier.SUSPEND in it.modifiers }
            return BinderServiceType(
                className = decl.toClassName(),
                binderClassName = binderClassNameOf(decl),
                hasSuspend = hasSuspend,
                nullable = nullable,
            )
        }
        if (isParcelable(decl)) {
            decl.containingFile?.let(dependencies::add)
            val polymorphic = decl.classKind == ClassKind.INTERFACE ||
                Modifier.ABSTRACT in decl.modifiers ||
                Modifier.OPEN in decl.modifiers ||
                Modifier.SEALED in decl.modifiers
            return ParcelableType(
                className = decl.toClassName(),
                nullable = nullable,
                polymorphic = polymorphic,
            )
        }
        logger.error(
            "Unsupported @BinderService type '${decl.qualifiedName?.asString()}': " +
                "must be primitive, String, ByteArray, IBinder, Parcelable, List/Array, or @BinderService",
            site,
        )
        return null
    }

    private fun binderClassNameOf(decl: KSClassDeclaration): ClassName {
        val simpleName = "${decl.toClassName().simpleNames.joinToString("")}Binder"
        return ClassName(decl.packageName.asString(), simpleName)
    }

    private fun isParcelable(decl: KSClassDeclaration): Boolean = isSubtypeOf(decl, PARCELABLE_FQCN)

    private fun isSubtypeOf(
        decl: KSClassDeclaration,
        targetFqcn: String,
        visited: MutableSet<String> = mutableSetOf(),
    ): Boolean {
        val fq = decl.qualifiedName?.asString() ?: return false
        if (fq == targetFqcn) return true
        if (!visited.add(fq)) return false
        for (superRef in decl.superTypes) {
            val superDecl = superRef.resolve().declaration as? KSClassDeclaration ?: continue
            if (isSubtypeOf(superDecl, targetFqcn, visited)) return true
        }
        return false
    }

    private fun holdsFileDescriptor(
        type: KSType,
        visited: MutableSet<String> = mutableSetOf(),
    ): Boolean {
        val decl = type.declaration as? KSClassDeclaration ?: return false
        val fq = decl.qualifiedName?.asString() ?: return false
        if (fq == PFD_FQCN) return true
        if (type.arguments.any { arg ->
                val argType = arg.type?.resolve() ?: return@any false
                holdsFileDescriptor(argType, visited)
            }
        ) {
            return true
        }
        if (fq == "kotlin.collections.List" || fq == "kotlin.Array") return false
        if (!visited.add(fq)) return false
        return decl.getAllProperties().any { prop ->
            holdsFileDescriptor(prop.type.resolve(), visited)
        }
    }

    private fun KSAnnotated.hasAnnotation(fqcn: String): Boolean = annotations.any {
        it.annotationType.resolve().declaration.qualifiedName?.asString() == fqcn
    }

    private companion object {
        const val PARCELABLE_FQCN = "android.os.Parcelable"
        const val CLOSEABLE_FQCN = "java.io.Closeable"
        const val PFD_FQCN = "android.os.ParcelFileDescriptor"
        val IGNORED_METHODS = setOf("equals", "hashCode", "toString")
        val PRIMITIVE_MAP = mapOf(
            "kotlin.Boolean" to PrimitiveKind.BOOLEAN,
            "kotlin.Byte" to PrimitiveKind.BYTE,
            "kotlin.Int" to PrimitiveKind.INT,
            "kotlin.Long" to PrimitiveKind.LONG,
            "kotlin.Float" to PrimitiveKind.FLOAT,
            "kotlin.Double" to PrimitiveKind.DOUBLE,
        )
    }
}

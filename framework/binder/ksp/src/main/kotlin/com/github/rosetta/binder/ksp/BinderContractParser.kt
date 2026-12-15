package com.github.rosetta.binder.ksp

import com.github.rosetta.binder.annotations.BinderService
import com.github.rosetta.binder.annotations.Oneway
import com.github.rosetta.binder.ksp.BinderContractModel.ArrayType
import com.github.rosetta.binder.ksp.BinderContractModel.BinderServiceType
import com.github.rosetta.binder.ksp.BinderContractModel.ByteArrayType
import com.github.rosetta.binder.ksp.BinderContractModel.CodecType
import com.github.rosetta.binder.ksp.BinderContractModel.IBinderType
import com.github.rosetta.binder.ksp.BinderContractModel.ListType
import com.github.rosetta.binder.ksp.BinderContractModel.MethodKind
import com.github.rosetta.binder.ksp.BinderContractModel.MethodSpec
import com.github.rosetta.binder.ksp.BinderContractModel.ParamSpec
import com.github.rosetta.binder.ksp.BinderContractModel.ParcelableType
import com.github.rosetta.binder.ksp.BinderContractModel.PrimitiveKind
import com.github.rosetta.binder.ksp.BinderContractModel.PrimitiveType
import com.github.rosetta.binder.ksp.BinderContractModel.ServiceSpec
import com.github.rosetta.binder.ksp.BinderContractModel.StringType
import com.github.rosetta.binder.ksp.BinderContractModel.UnitType
import com.google.devtools.ksp.getDeclaredFunctions
import com.google.devtools.ksp.processing.KSPLogger
import com.google.devtools.ksp.symbol.ClassKind
import com.google.devtools.ksp.symbol.KSAnnotated
import com.google.devtools.ksp.symbol.KSClassDeclaration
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
        val simpleName = decl.simpleName.asString()
        val descriptor = decl.qualifiedName?.asString() ?: "$pkg.$simpleName"
        val className = decl.toClassName()
        val binderClassName = ClassName(pkg, "${simpleName}Binder")
        val isInternal = Modifier.INTERNAL in decl.modifiers

        val methods = mutableListOf<MethodSpec>()
        val seenNames = mutableSetOf<String>()
        var valid = true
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
            val parsed = parseMethod(fn, methods.size)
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
            containingFile = decl.containingFile,
        )
    }

    private fun parseMethod(fn: KSFunctionDeclaration, txOffset: Int): MethodSpec? {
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
        val returnCodec = resolveCodecType(rawReturn, allowUnit = true, site = fn) ?: return null
        if (isOneway && returnCodec !is UnitType) {
            logger.error("@Oneway methods must return Unit", fn)
            return null
        }
        if (isSuspend && rawReturn.declaration is KSClassDeclaration) {
            val returnDecl = rawReturn.declaration as KSClassDeclaration
            if (holdsFileDescriptor(returnDecl) && !isSubtypeOf(returnDecl, CLOSEABLE_FQCN)) {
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
            val codec = resolveCodecType(resolved, allowUnit = false, site = param) ?: return null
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

    private fun resolveCodecType(type: KSType, allowUnit: Boolean, site: KSNode): CodecType? {
        val decl = type.declaration as? KSClassDeclaration
        if (decl == null) {
            logger.error("Unsupported non-class type '$type' in @BinderService", site)
            return null
        }
        val fqName = decl.qualifiedName?.asString() ?: ""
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
                val elemCodec = resolveCodecType(elemType, allowUnit = false, site = site)
                    ?: return null
                ListType(elemCodec, nullable)
            }

            "kotlin.Array" -> {
                val elemType = type.arguments.firstOrNull()?.type?.resolve()
                if (elemType == null) {
                    logger.error("Array requires an explicit element type argument", site)
                    return null
                }
                val elemCodec = resolveCodecType(elemType, allowUnit = false, site = site)
                    ?: return null
                ArrayType(elemCodec, nullable)
            }

            else -> resolveClassCodec(decl, nullable, site)
        }
    }

    private fun resolveClassCodec(
        decl: KSClassDeclaration,
        nullable: Boolean,
        site: KSNode,
    ): CodecType? {
        if (decl.classKind == ClassKind.INTERFACE &&
            decl.hasAnnotation(BinderService::class.java.name)
        ) {
            val pkg = decl.packageName.asString()
            val simpleName = decl.simpleName.asString()
            val hasSuspend = decl.getDeclaredFunctions().any { Modifier.SUSPEND in it.modifiers }
            return BinderServiceType(
                className = decl.toClassName(),
                binderClassName = ClassName(pkg, "${simpleName}Binder"),
                hasSuspend = hasSuspend,
                nullable = nullable,
            )
        }
        if (isParcelable(decl)) {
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
        decl: KSClassDeclaration,
        visited: MutableSet<String> = mutableSetOf(),
    ): Boolean {
        val fq = decl.qualifiedName?.asString() ?: return false
        if (fq == PFD_FQCN) return true
        if (!visited.add(fq)) return false
        return decl.getAllProperties().any { prop ->
            val propDecl = prop.type.resolve().declaration as? KSClassDeclaration
            propDecl != null && holdsFileDescriptor(propDecl, visited)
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

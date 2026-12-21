package buildtools.hilt

import com.squareup.javapoet.AnnotationSpec
import com.squareup.javapoet.ArrayTypeName
import com.squareup.javapoet.ClassName
import com.squareup.javapoet.CodeBlock
import com.squareup.javapoet.ParameterizedTypeName
import com.squareup.javapoet.TypeName
import com.squareup.javapoet.TypeVariableName
import com.squareup.javapoet.WildcardTypeName
import org.objectweb.asm.Opcodes
import org.objectweb.asm.Type
import org.objectweb.asm.signature.SignatureReader
import org.objectweb.asm.signature.SignatureVisitor
import org.objectweb.asm.tree.AnnotationNode

/**
 * Converts JVM generic method signatures, ASM [Type] descriptors, and ASM [AnnotationNode]s into
 * JavaPoet [TypeName] and [AnnotationSpec] values.
 */
object JvmSignatureParser {
    fun parseMethodReturnType(
        descriptor: String,
        signature: String?,
        classpath: ClasspathIndex,
    ): TypeName {
        if (signature == null) {
            return asmTypeToTypeName(Type.getReturnType(descriptor), classpath)
        }
        var parsed: TypeName? = null
        SignatureReader(signature).accept(
            object : SignatureVisitor(Opcodes.ASM9) {
                override fun visitReturnType(): SignatureVisitor =
                    TypeSignatureCollector(classpath) { parsed = it }
            },
        )
        return requireNotNull(parsed) {
            "Failed to parse generic return type from JVM signature '$signature'"
        }
    }

    fun asmTypeToTypeName(type: Type, classpath: ClasspathIndex): TypeName = when (type.sort) {
        Type.VOID -> TypeName.VOID
        Type.BOOLEAN -> TypeName.BOOLEAN
        Type.BYTE -> TypeName.BYTE
        Type.CHAR -> TypeName.CHAR
        Type.SHORT -> TypeName.SHORT
        Type.INT -> TypeName.INT
        Type.LONG -> TypeName.LONG
        Type.FLOAT -> TypeName.FLOAT
        Type.DOUBLE -> TypeName.DOUBLE
        Type.ARRAY -> ArrayTypeName.of(asmTypeToTypeName(type.elementType, classpath))
        Type.OBJECT -> classpath.resolveClassName(type.internalName)
        else -> error("Unsupported ASM type sort ${type.sort} for '$type'")
    }

    fun toAnnotationSpec(node: AnnotationNode, classpath: ClasspathIndex): AnnotationSpec {
        val internal = node.desc.substring(1, node.desc.length - 1)
        val builder = AnnotationSpec.builder(classpath.resolveClassName(internal))
        val raw = node.values.orEmpty()
        val members = (0 until raw.size step 2)
            .map { (raw[it] as String) to raw[it + 1] }
            .sortedBy { it.first }
        for ((name, value) in members) {
            builder.addMember(name, formatAnnotationValue(value, classpath))
        }
        return builder.build()
    }

    private fun formatAnnotationValue(value: Any?, classpath: ClasspathIndex): CodeBlock =
        when (value) {
            is String -> CodeBlock.of("\$S", value)

            is Boolean, is Int, is Short, is Byte -> CodeBlock.of("\$L", value)

            is Long -> CodeBlock.of("\$LL", value)

            is Float -> CodeBlock.of("\$LF", value)

            is Double -> CodeBlock.of("\$LD", value)

            is Char -> CodeBlock.of("'\$L'", escapeChar(value))

            is Type -> CodeBlock.of("\$T.class", asmTypeToTypeName(value, classpath))

            is Array<*> -> {
                val enumDesc = requireNotNull(value[0]) as String
                val constName = requireNotNull(value[1]) as String
                val internal = enumDesc.substring(1, enumDesc.length - 1)
                CodeBlock.of("\$T.\$L", classpath.resolveClassName(internal), constName)
            }

            is AnnotationNode -> CodeBlock.of("\$L", toAnnotationSpec(value, classpath))

            is List<*> -> formatList(value, classpath)

            is BooleanArray -> formatList(value.toList(), classpath)

            is ByteArray -> formatList(value.toList(), classpath)

            is ShortArray -> formatList(value.toList(), classpath)

            is CharArray -> formatList(value.toList(), classpath)

            is IntArray -> formatList(value.toList(), classpath)

            is LongArray -> formatList(value.toList(), classpath)

            is FloatArray -> formatList(value.toList(), classpath)

            is DoubleArray -> formatList(value.toList(), classpath)

            else -> error("Unsupported ASM annotation member value: $value")
        }

    private fun formatList(values: List<*>, classpath: ClasspathIndex): CodeBlock =
        CodeBlock.builder()
            .add("{")
            .add(CodeBlock.join(values.map { formatAnnotationValue(it, classpath) }, ", "))
            .add("}")
            .build()

    private fun escapeChar(ch: Char): String = when (ch) {
        '\\' -> "\\\\"
        '\'' -> "\\'"
        '\n' -> "\\n"
        '\r' -> "\\r"
        '\t' -> "\\t"
        else -> ch.toString()
    }

    private class TypeSignatureCollector(
        private val classpath: ClasspathIndex,
        private val onFinish: (TypeName) -> Unit,
    ) : SignatureVisitor(Opcodes.ASM9) {
        private var outerParameterized: ParameterizedTypeName? = null
        private var currentClass: ClassName? = null
        private var currentInnerName: String? = null
        private val currentArgs = mutableListOf<TypeName>()

        override fun visitBaseType(descriptor: Char) {
            onFinish(asmTypeToTypeName(Type.getType(descriptor.toString()), classpath))
        }

        override fun visitTypeVariable(name: String) = onFinish(TypeVariableName.get(name))

        override fun visitArrayType(): SignatureVisitor =
            TypeSignatureCollector(classpath) { elem -> onFinish(ArrayTypeName.of(elem)) }

        override fun visitClassType(name: String) {
            outerParameterized = null
            currentClass = classpath.resolveClassName(name)
            currentInnerName = null
            currentArgs.clear()
        }

        override fun visitInnerClassType(name: String) {
            when (val outer = finalizeCurrent()) {
                is ParameterizedTypeName -> {
                    outerParameterized = outer
                    currentClass = null
                    currentInnerName = name
                }

                is ClassName -> {
                    outerParameterized = null
                    currentClass = outer.nestedClass(name)
                    currentInnerName = null
                }

                else -> error("Unexpected outer type '$outer' for inner class '$name'")
            }
            currentArgs.clear()
        }

        override fun visitTypeArgument() {
            currentArgs += WildcardTypeName.subtypeOf(TypeName.OBJECT)
        }

        override fun visitTypeArgument(wildcard: Char): SignatureVisitor =
            TypeSignatureCollector(classpath) { arg ->
                currentArgs += when (wildcard) {
                    INSTANCEOF -> arg
                    EXTENDS -> WildcardTypeName.subtypeOf(arg)
                    SUPER -> WildcardTypeName.supertypeOf(arg)
                    else -> error("Unknown JVM type-argument wildcard '$wildcard'")
                }
            }

        override fun visitEnd() = onFinish(finalizeCurrent())

        private fun finalizeCurrent(): TypeName {
            outerParameterized?.let { outer ->
                val inner = requireNotNull(currentInnerName) { "Missing inner class name" }
                return outer.nestedClass(inner, currentArgs.toList())
            }
            val base = requireNotNull(currentClass) { "Missing class type before visitEnd()" }
            return if (currentArgs.isEmpty()) {
                base
            } else {
                ParameterizedTypeName.get(base, *currentArgs.toTypedArray())
            }
        }
    }
}

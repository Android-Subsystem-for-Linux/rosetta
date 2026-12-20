package buildtools.gobind.codegen

import buildtools.gobind.codegen.KotlinEmitterHelpers.fileSpecBuilder
import com.squareup.kotlinpoet.BOOLEAN
import com.squareup.kotlinpoet.BYTE_ARRAY
import com.squareup.kotlinpoet.ClassName
import com.squareup.kotlinpoet.DOUBLE
import com.squareup.kotlinpoet.FLOAT
import com.squareup.kotlinpoet.FileSpec
import com.squareup.kotlinpoet.FunSpec
import com.squareup.kotlinpoet.INT
import com.squareup.kotlinpoet.KModifier
import com.squareup.kotlinpoet.LONG
import com.squareup.kotlinpoet.PropertySpec
import com.squareup.kotlinpoet.STRING
import com.squareup.kotlinpoet.TypeSpec

/** Generates `GoException.kt` and `GoBuffer.kt` for the shared gobind runtime. */
internal object RuntimeBufferEmitter {
    private val BYTE_ARRAY_OUTPUT_STREAM = ClassName("java.io", "ByteArrayOutputStream")
    private val RUNTIME_EXCEPTION = ClassName("java.lang", "RuntimeException")

    fun emitGoException(runtimePackage: String): FileSpec {
        val type = TypeSpec.classBuilder("GoException")
            .primaryConstructor(
                FunSpec.constructorBuilder()
                    .addParameter("message", STRING)
                    .build(),
            )
            .superclass(RUNTIME_EXCEPTION)
            .addSuperclassConstructorParameter("message")
            .build()
        return fileSpecBuilder(runtimePackage, "GoException")
            .addType(type)
            .build()
    }

    fun emitGoBuffer(runtimePackage: String): FileSpec {
        val goException = ClassName(runtimePackage, "GoException")
        return fileSpecBuilder(runtimePackage, "GoBuffer")
            .addType(buildWriter())
            .addType(buildReader(goException))
            .build()
    }

    private fun buildWriter(): TypeSpec = TypeSpec.classBuilder("GoBufferWriter")
        .addProperty(
            PropertySpec.builder("buffer", BYTE_ARRAY_OUTPUT_STREAM, KModifier.PRIVATE)
                .initializer("%T()", BYTE_ARRAY_OUTPUT_STREAM)
                .build(),
        )
        .addFunction(
            FunSpec.builder("writeBool")
                .addParameter("v", BOOLEAN)
                .addStatement("buffer.write(if (v) 1 else 0)")
                .build(),
        )
        .addFunction(
            FunSpec.builder("writeInt32")
                .addParameter("v", INT)
                .addStatement("buffer.write((v ushr 24) and 0xFF)")
                .addStatement("buffer.write((v ushr 16) and 0xFF)")
                .addStatement("buffer.write((v ushr 8) and 0xFF)")
                .addStatement("buffer.write(v and 0xFF)")
                .build(),
        )
        .addFunction(
            FunSpec.builder("writeInt64")
                .addParameter("v", LONG)
                .addStatement("buffer.write(((v ushr 56) and 0xFFL).toInt())")
                .addStatement("buffer.write(((v ushr 48) and 0xFFL).toInt())")
                .addStatement("buffer.write(((v ushr 40) and 0xFFL).toInt())")
                .addStatement("buffer.write(((v ushr 32) and 0xFFL).toInt())")
                .addStatement("buffer.write(((v ushr 24) and 0xFFL).toInt())")
                .addStatement("buffer.write(((v ushr 16) and 0xFFL).toInt())")
                .addStatement("buffer.write(((v ushr 8) and 0xFFL).toInt())")
                .addStatement("buffer.write((v and 0xFFL).toInt())")
                .build(),
        )
        .addFunction(
            FunSpec.builder("writeFloat32")
                .addParameter("v", FLOAT)
                .addStatement("writeInt32(v.toRawBits())")
                .build(),
        )
        .addFunction(
            FunSpec.builder("writeFloat64")
                .addParameter("v", DOUBLE)
                .addStatement("writeInt64(v.toRawBits())")
                .build(),
        )
        .addFunction(
            FunSpec.builder("writeString")
                .addParameter("v", STRING)
                .addStatement("val utf8 = v.toByteArray(Charsets.UTF_8)")
                .addStatement("writeInt32(utf8.size)")
                .addStatement("writeRaw(utf8)")
                .build(),
        )
        .addFunction(
            FunSpec.builder("writeBytes")
                .addParameter("v", BYTE_ARRAY)
                .addStatement("writeInt32(v.size)")
                .addStatement("writeRaw(v)")
                .build(),
        )
        .addFunction(
            FunSpec.builder("toByteArray")
                .returns(BYTE_ARRAY)
                .addStatement("return buffer.toByteArray()")
                .build(),
        )
        .addFunction(
            FunSpec.builder("writeRaw")
                .addModifiers(KModifier.PRIVATE)
                .addParameter("bytes", BYTE_ARRAY)
                .beginControlFlow("if (bytes.isNotEmpty())")
                .addStatement("buffer.write(bytes, 0, bytes.size)")
                .endControlFlow()
                .build(),
        )
        .build()

    private fun buildReader(goException: ClassName): TypeSpec =
        TypeSpec.classBuilder("GoBufferReader")
            .primaryConstructor(
                FunSpec.constructorBuilder()
                    .addParameter("data", BYTE_ARRAY)
                    .build(),
            )
            .addProperty(
                PropertySpec.builder("data", BYTE_ARRAY, KModifier.PRIVATE)
                    .initializer("data")
                    .build(),
            )
            .addProperty(
                PropertySpec.builder("offset", INT, KModifier.PRIVATE)
                    .mutable(true)
                    .initializer("0")
                    .build(),
            )
            .addFunction(
                FunSpec.builder("readBool")
                    .returns(BOOLEAN)
                    .addStatement("requireBytes(1)")
                    .addStatement("return data[offset++].toInt() != 0")
                    .build(),
            )
            .addFunction(buildReadInt32())
            .addFunction(buildReadInt64())
            .addFunction(
                FunSpec.builder("readFloat32")
                    .returns(FLOAT)
                    .addStatement("return Float.fromBits(readInt32())")
                    .build(),
            )
            .addFunction(
                FunSpec.builder("readFloat64")
                    .returns(DOUBLE)
                    .addStatement("return Double.fromBits(readInt64())")
                    .build(),
            )
            .addFunction(
                FunSpec.builder("readString")
                    .returns(STRING)
                    .addStatement("val len = readInt32()")
                    .addStatement("requireBytes(len)")
                    .addStatement("if (len == 0) return \"\"")
                    .addStatement("val s = String(data, offset, len, Charsets.UTF_8)")
                    .addStatement("offset += len")
                    .addStatement("return s")
                    .build(),
            )
            .addFunction(
                FunSpec.builder("readBytes")
                    .returns(BYTE_ARRAY)
                    .addStatement("val len = readInt32()")
                    .addStatement("requireBytes(len)")
                    .addStatement("if (len == 0) return ByteArray(0)")
                    .addStatement("val out = data.copyOfRange(offset, offset + len)")
                    .addStatement("offset += len")
                    .addStatement("return out")
                    .build(),
            )
            .addFunction(
                FunSpec.builder("requireBytes")
                    .addModifiers(KModifier.PRIVATE)
                    .addParameter("count", INT)
                    .beginControlFlow("if (count < 0 || count > data.size - offset)")
                    .addStatement("throw %T(%S)", goException, "truncated gobind buffer")
                    .endControlFlow()
                    .build(),
            )
            .build()

    private fun buildReadInt32(): FunSpec = FunSpec.builder("readInt32")
        .returns(INT)
        .addStatement("requireBytes(4)")
        .addStatement(
            "val v = ((data[offset].toInt() and 0xFF) shl 24) or\n" +
                "    ((data[offset + 1].toInt() and 0xFF) shl 16) or\n" +
                "    ((data[offset + 2].toInt() and 0xFF) shl 8) or\n" +
                "    (data[offset + 3].toInt() and 0xFF)",
        )
        .addStatement("offset += 4")
        .addStatement("return v")
        .build()

    private fun buildReadInt64(): FunSpec = FunSpec.builder("readInt64")
        .returns(LONG)
        .addStatement("requireBytes(8)")
        .addStatement(
            "val v = ((data[offset].toLong() and 0xFFL) shl 56) or\n" +
                "    ((data[offset + 1].toLong() and 0xFFL) shl 48) or\n" +
                "    ((data[offset + 2].toLong() and 0xFFL) shl 40) or\n" +
                "    ((data[offset + 3].toLong() and 0xFFL) shl 32) or\n" +
                "    ((data[offset + 4].toLong() and 0xFFL) shl 24) or\n" +
                "    ((data[offset + 5].toLong() and 0xFFL) shl 16) or\n" +
                "    ((data[offset + 6].toLong() and 0xFFL) shl 8) or\n" +
                "    (data[offset + 7].toLong() and 0xFFL)",
        )
        .addStatement("offset += 8")
        .addStatement("return v")
        .build()
}

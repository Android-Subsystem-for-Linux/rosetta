package com.github.asl.binder.ksp

import com.github.asl.binder.ksp.BinderContractModel.MethodKind
import com.github.asl.binder.ksp.BinderContractModel.MethodSpec
import com.github.asl.binder.ksp.BinderContractModel.ParamSpec
import com.github.asl.binder.ksp.BinderContractModel.PrimitiveKind
import com.github.asl.binder.ksp.BinderContractModel.PrimitiveType
import com.github.asl.binder.ksp.BinderContractModel.ServiceSpec
import com.github.asl.binder.ksp.BinderContractModel.StringType
import com.github.asl.binder.ksp.BinderContractModel.UnitType
import com.google.devtools.ksp.processing.CodeGenerator
import com.google.devtools.ksp.processing.Dependencies
import com.google.devtools.ksp.symbol.KSFile
import com.squareup.kotlinpoet.ClassName
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.OutputStream
import org.junit.Assert.assertTrue
import org.junit.Test

class BinderCodeGenTest {
    private class CapturingCodeGenerator : CodeGenerator {
        val files = linkedMapOf<String, ByteArrayOutputStream>()

        override val generatedFile: Collection<File> = emptyList()

        override fun createNewFile(
            dependencies: Dependencies,
            packageName: String,
            fileName: String,
            extensionName: String,
        ): OutputStream = ByteArrayOutputStream().also { out ->
            files["$packageName.$fileName.$extensionName"] = out
        }

        override fun createNewFileByPath(
            dependencies: Dependencies,
            path: String,
            extensionName: String,
        ): OutputStream = ByteArrayOutputStream().also { out ->
            files["$path.$extensionName"] = out
        }

        override fun associate(
            sources: List<KSFile>,
            packageName: String,
            fileName: String,
            extensionName: String,
        ) = Unit

        override fun associateByPath(sources: List<KSFile>, path: String, extensionName: String) =
            Unit

        override fun associateWithClasses(
            classes: List<com.google.devtools.ksp.symbol.KSClassDeclaration>,
            packageName: String,
            fileName: String,
            extensionName: String,
        ) = Unit
    }

    @Test
    fun syncAndOnewayArgumentUnpackingRunsInsideDispatchErrorBoundaries() {
        val spec = ServiceSpec(
            pkg = "com.example.rpc",
            simpleName = "DemoService",
            descriptor = "com.example.rpc.DemoService",
            className = ClassName("com.example.rpc", "DemoService"),
            binderClassName = ClassName("com.example.rpc", "DemoServiceBinder"),
            isInternal = false,
            methods = listOf(
                MethodSpec(
                    name = "echoSync",
                    txOffset = 0,
                    kind = MethodKind.SYNC,
                    params = listOf(ParamSpec("label", StringType(nullable = false))),
                    returnType = PrimitiveType(PrimitiveKind.INT, nullable = false),
                ),
                MethodSpec(
                    name = "notifyOneway",
                    txOffset = 1,
                    kind = MethodKind.ONEWAY,
                    params = listOf(ParamSpec("label", StringType(nullable = false))),
                    returnType = UnitType,
                ),
                MethodSpec(
                    name = "fetchAsync",
                    txOffset = 2,
                    kind = MethodKind.SUSPEND,
                    params = listOf(ParamSpec("label", StringType(nullable = false))),
                    returnType = StringType(nullable = false),
                ),
            ),
            containingFile = null,
        )

        val generator = CapturingCodeGenerator()
        BinderCodeGen.emit(spec, generator)
        val generated = checkNotNull(generator.files["com.example.rpc.DemoServiceBinder.kt"])
            .toString(Charsets.UTF_8.name())

        val syncBranch = generated.substringAfter("TX_ECHO_SYNC ->")
            .substringBefore("TX_NOTIFY_ONEWAY ->")
        val syncDispatchIdx = syncBranch.indexOf("dispatchSync(")
        val syncReadIdx = syncBranch.indexOf("val p0 =")
        assertTrue(
            "SYNC argument unpacking must occur inside dispatchSync:\n$syncBranch",
            syncDispatchIdx in 0 until syncReadIdx,
        )

        val onewayBranch = generated.substringAfter("TX_NOTIFY_ONEWAY ->")
            .substringBefore("TX_FETCH_ASYNC ->")
        val onewayDispatchIdx = onewayBranch.indexOf("dispatchOneway")
        val onewayReadIdx = onewayBranch.indexOf("val p0 =")
        assertTrue(
            "ONEWAY argument unpacking must occur inside dispatchOneway:\n$onewayBranch",
            onewayDispatchIdx in 0 until onewayReadIdx,
        )

        val asyncBranch = generated.substringAfter("TX_FETCH_ASYNC ->")
        val asyncDispatchIdx = asyncBranch.indexOf("dispatchAsyncRead(header)")
        val asyncReadIdx = asyncBranch.indexOf("val p0 =")
        assertTrue(
            "SUSPEND argument unpacking must stay inside dispatchAsyncRead:\n$asyncBranch",
            asyncDispatchIdx in 0 until asyncReadIdx,
        )
    }
}

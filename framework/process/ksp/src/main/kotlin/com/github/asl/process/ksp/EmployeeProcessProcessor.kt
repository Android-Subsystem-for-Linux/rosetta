/* 根据 @EmployeeProcess 生成 Service 子类、索引表与 manifest 条目。 */
package com.github.asl.process.ksp

import com.github.asl.process.annotations.EmployeeProcess
import com.google.devtools.ksp.processing.CodeGenerator
import com.google.devtools.ksp.processing.Dependencies
import com.google.devtools.ksp.processing.Resolver
import com.google.devtools.ksp.processing.SymbolProcessor
import com.google.devtools.ksp.processing.SymbolProcessorEnvironment
import com.google.devtools.ksp.symbol.KSAnnotated
import com.google.devtools.ksp.symbol.KSClassDeclaration
import com.google.devtools.ksp.symbol.KSFile
import com.squareup.kotlinpoet.ClassName
import com.squareup.kotlinpoet.FileSpec
import com.squareup.kotlinpoet.FunSpec
import com.squareup.kotlinpoet.KModifier
import com.squareup.kotlinpoet.ParameterizedTypeName.Companion.parameterizedBy
import com.squareup.kotlinpoet.PropertySpec
import com.squareup.kotlinpoet.TypeSpec
import com.squareup.kotlinpoet.WildcardTypeName
import com.squareup.kotlinpoet.ksp.toClassName
import com.squareup.kotlinpoet.ksp.writeTo
import java.io.File

class EmployeeProcessProcessor(env: SymbolProcessorEnvironment) : SymbolProcessor {
    private val cg: CodeGenerator = env.codeGenerator
    private val logger = env.logger
    private val manifestOut: String? = env.options["manifest.out"]
    private val processed = mutableSetOf<String>()
    private val groups = mutableListOf<ProcessGroup>()
    private var failed = false

    override fun process(resolver: Resolver): List<KSAnnotated> {
        val syms = resolver
            .getSymbolsWithAnnotation(EmployeeProcess::class.java.name)
            .toList()
        syms.forEach { symbol ->
            if (symbol is KSClassDeclaration) {
                val identity = symbol.qualifiedName?.asString()
                if (identity != null && processed.add(identity)) generate(symbol)
            } else {
                failed = true
                logger.error("@EmployeeProcess 只接受 Service 类", symbol)
            }
        }
        return emptyList()
    }

    override fun finish() {
        if (!failed && groups.isNotEmpty() && manifestOut != null) {
            val file = File(manifestOut)
            file.parentFile?.mkdirs()
            file.writeText(processManifest(groups))
        }
    }

    private fun generate(decl: KSClassDeclaration) {
        val pkg = decl.packageName.asString()
        val base = decl.simpleName.asString()
        val baseClass = decl.toClassName()
        val ann = decl.annotations.firstOrNull {
            it.annotationType.resolve().declaration.qualifiedName?.asString() ==
                EmployeeProcess::class.java.name
        }
        if (ann == null) {
            failed = true
            logger.error("无 @EmployeeProcess 注解", decl)
            return
        }
        val args = ann.arguments.associate { it.name?.asString() to it.value }
        val count = args["count"] as? Int
        val name = args["name"] as? String
        if (count == null || count !in 1..MAX_COMPONENTS) {
            failed = true
            logger.error("@EmployeeProcess count 非法: $count(须 1..1024)", decl)
            return
        }
        if (name == null || !PROCESS_NAME.matches(name)) {
            failed = true
            logger.error("@EmployeeProcess name 非法: \"$name\"(须 ${PROCESS_NAME.pattern})", decl)
            return
        }

        val group = "${base}Group"
        val spec = ProcessGroup(pkg, group, count, name)
        val conflict = processGroupConflict(groups + spec)
        if (conflict != null) {
            failed = true
            logger.error(conflict, decl)
            return
        }
        groups.add(spec)
        generateGroup(pkg, base, group, baseClass, count, name, decl.containingFile)
    }

    private fun generateGroup(
        pkg: String,
        base: String,
        group: String,
        baseClass: ClassName,
        count: Int,
        name: String,
        originatingFile: KSFile?,
    ) {
        val obj = TypeSpec.objectBuilder(group)
            .addKdoc(
                "由 @EmployeeProcess($count, \"$name\") 在 $base 上生成。\n" +
                    "槽号 ↔ Service 类 ↔ 进程名映射；进程名 = " +
                    ":${name}0…${count - 1}。manifest 条目同名生成\n(二进制名 " +
                    "$group\$ProcessN)。",
            )
            .addProperty(
                PropertySpec.builder("Count", Int::class)
                    .addModifiers(KModifier.CONST)
                    .addKdoc("进程组件数量")
                    .initializer("%L", count)
                    .build(),
            )
        for (i in 0 until count) {
            obj.addType(
                TypeSpec.classBuilder("Process$i")
                    .addKdoc("生成的组件槽 $i；进程名 = :$name$i。")
                    .superclass(baseClass)
                    .build(),
            )
        }
        obj.addFunction(ofFun(pkg, group, baseClass, count))
        val dependencies = Dependencies(
            aggregating = true,
            sources = listOfNotNull(originatingFile).toTypedArray(),
        )
        FileSpec.builder(pkg, group).addType(obj.build()).build()
            .writeTo(cg, dependencies)
    }

    private fun ofFun(pkg: String, group: String, baseClass: ClassName, count: Int): FunSpec {
        val funBuilder = FunSpec.builder("of")
            .addAnnotation(JvmStatic::class)
            .addKdoc("按槽号取得 Service 组件类；越界抛出异常。")
            .addParameter("index", Int::class)
            .returns(
                ClassName("java.lang", "Class")
                    .parameterizedBy(WildcardTypeName.producerOf(baseClass)),
            )
            .beginControlFlow("return when (index)")
        // 每子类一行,编译期全量绑定(零反射)
        for (i in 0 until count) {
            funBuilder.addStatement("%L -> %T::class.java", i, ClassName(pkg, group, "Process$i"))
        }
        return funBuilder
            .addStatement("else -> throw IllegalArgumentException(\"索引越界: %L\")", "\$index")
            .endControlFlow()
            .build()
    }

    internal companion object {
        private const val MAX_COMPONENTS = 1024
        private val PROCESS_NAME = Regex("[a-zA-Z][a-zA-Z0-9_]*")

        internal data class ProcessGroup(
            val packageName: String,
            val group: String,
            val count: Int,
            val prefix: String,
        ) {
            fun component(index: Int) = "$packageName.$group\$Process$index"

            fun process(index: Int) = ":$prefix$index"
        }

        internal fun processGroupConflict(groups: List<ProcessGroup>): String? {
            val files = mutableSetOf<String>()
            val components = mutableSetOf<String>()
            val processes = mutableSetOf<String>()
            return groups.firstNotNullOfOrNull { group ->
                if (!files.add("${group.packageName}.${group.group}")) {
                    "生成文件冲突: ${group.group}"
                } else {
                    (0 until group.count).firstNotNullOfOrNull { index ->
                        when {
                            !components.add(
                                group.component(index),
                            ) -> "组件名冲突: ${group.component(index)}"

                            !processes.add(group.process(index)) -> "进程名冲突: ${group.process(index)}"

                            else -> null
                        }
                    }
                }
            }
        }

        internal fun processManifest(groups: List<ProcessGroup>): String {
            require(processGroupConflict(groups) == null)
            return buildString {
                appendLine("""<?xml version="1.0" encoding="UTF-8"?>""")
                appendLine(
                    """<manifest xmlns:android="http://schemas.android.com/apk/res/android">""",
                )
                appendLine("    <application>")
                for (group in groups.sortedBy { "${it.packageName}.${it.group}" }) {
                    for (index in 0 until group.count) {
                        append("        <service ")
                        append("""android:name="${group.component(index)}" """)
                        append("""android:process="${group.process(index)}" """)
                        appendLine("""android:exported="false"/>""")
                    }
                }
                appendLine("    </application>")
                appendLine("</manifest>")
            }
        }
    }
}

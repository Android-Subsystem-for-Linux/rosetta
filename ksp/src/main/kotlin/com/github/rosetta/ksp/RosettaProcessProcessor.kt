/* 根据 @RosettaProcess 生成 Service 子类、索引表与 manifest 条目。 */
package com.github.rosetta.ksp

import com.github.rosetta.annotations.RosettaProcess
import com.google.auto.service.AutoService
import com.google.devtools.ksp.processing.CodeGenerator
import com.google.devtools.ksp.processing.Dependencies
import com.google.devtools.ksp.processing.Resolver
import com.google.devtools.ksp.processing.SymbolProcessor
import com.google.devtools.ksp.processing.SymbolProcessorEnvironment
import com.google.devtools.ksp.processing.SymbolProcessorProvider
import com.google.devtools.ksp.symbol.KSAnnotated
import com.google.devtools.ksp.symbol.KSClassDeclaration
import com.google.devtools.ksp.symbol.Modifier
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
import java.io.StringWriter
import javax.xml.XMLConstants
import javax.xml.parsers.DocumentBuilderFactory
import javax.xml.transform.OutputKeys
import javax.xml.transform.TransformerFactory
import javax.xml.transform.dom.DOMSource
import javax.xml.transform.stream.StreamResult



@AutoService(SymbolProcessorProvider::class)
class RosettaProcessProcessorProvider : SymbolProcessorProvider {
    override fun create(environment: SymbolProcessorEnvironment): SymbolProcessor =
        RosettaProcessProcessor(environment)
}

class RosettaProcessProcessor(env: SymbolProcessorEnvironment) : SymbolProcessor {
    private val cg: CodeGenerator = env.codeGenerator
    private val logger = env.logger
    private val manifestOut: String? = env.options["manifest.out"]
    private val processed = mutableSetOf<String>()
    private val groups = mutableListOf<ProcessGroup>()
    private var failed = false

    override fun process(resolver: Resolver): List<KSAnnotated> {
        val syms = resolver
            .getSymbolsWithAnnotation(RosettaProcess::class.java.name)
            .toList()
        syms.forEach { symbol ->
            if (symbol is KSClassDeclaration) {
                val identity = symbol.qualifiedName?.asString()
                if (identity != null && processed.add(identity)) generate(symbol)
            } else {
                failed = true
                logger.error("@RosettaProcess 只接受 Service 类", symbol)
            }
        }
        return emptyList()
    }

    override fun finish() {
        if (!failed && manifestOut != null) {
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
                RosettaProcess::class.java.name
        }
        if (ann == null) {
            failed = true
            logger.error("无 @RosettaProcess 注解", decl)
            return
        }
        val args = ann.arguments.associate { it.name?.asString() to it.value }
        val count = args["count"] as? Int
        val name = args["name"] as? String
        val isolated = args["isolated"] as? Boolean ?: false
        if (count == null || count !in 1..1024) {
            failed = true
            logger.error("@RosettaProcess count 非法: $count(须 1..1024)", decl)
            return
        }
        if (name == null || !PROCESS_NAME.matches(name)) {
            failed = true
            logger.error(
                "@RosettaProcess name 非法: \"$name\"(须 ${PROCESS_NAME.pattern})", decl)
            return
        }

        val group = "${base}Group"
        if (Modifier.ABSTRACT !in decl.modifiers) {
            failed = true
            logger.error("@RosettaProcess 基类必须为 abstract", decl)
            return
        }
        val spec = ProcessGroup(pkg, group, count, name, isolated)
        val conflict = processGroupConflict(groups + spec)
        if (conflict != null) {
            failed = true
            logger.error(conflict, decl)
            return
        }
        groups.add(spec)
        generateGroup(pkg, base, group, baseClass, count, name)
    }

    private fun generateGroup(
        pkg: String, base: String, group: String,
        baseClass: ClassName, count: Int, name: String,
    ) {
        val obj = TypeSpec.objectBuilder(group)
            .addKdoc(
                "由 @RosettaProcess($count, \"$name\") 在 $base 上生成。\n" +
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
        FileSpec.builder(pkg, group).addType(obj.build()).build()
            .writeTo(cg, Dependencies(false))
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
            .addStatement("require(index in 0 until Count)")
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
        private val PROCESS_NAME = Regex("[a-zA-Z][a-zA-Z0-9_]*")
        internal data class ProcessGroup(
            val packageName: String,
            val group: String,
            val count: Int,
            val prefix: String,
            val isolated: Boolean,
        ) {
            fun component(index: Int) = "$packageName.$group\$Process$index"
            fun process(index: Int) = ":$prefix$index"
        }

        internal fun processGroupConflict(groups: List<ProcessGroup>): String? {
            val files = mutableSetOf<String>()
            val components = mutableSetOf<String>()
            val processes = mutableSetOf<String>()
            for (group in groups) {
                if (!files.add("${group.packageName}.${group.group}")) return "生成文件冲突: ${group.group}"
                for (index in 0 until group.count) {
                    if (!components.add(group.component(index))) return "组件名冲突: ${group.component(index)}"
                    if (!processes.add(group.process(index))) return "进程名冲突: ${group.process(index)}"
                }
            }
            return null
        }

        internal fun processManifest(groups: List<ProcessGroup>): String {
            require(processGroupConflict(groups) == null)
            val doc = DocumentBuilderFactory.newInstance().newDocumentBuilder().newDocument()
            val manifest = doc.createElement("manifest")
            manifest.setAttribute("xmlns:android", "http://schemas.android.com/apk/res/android")
            doc.appendChild(manifest)
            val application = doc.createElement("application")
            manifest.appendChild(application)
            for (group in groups.sortedBy { "${it.packageName}.${it.group}" }) {
                for (index in 0 until group.count) {
                    val service = doc.createElement("service")
                    service.setAttribute("android:name", group.component(index))
                    service.setAttribute("android:process", group.process(index))
                    service.setAttribute("android:exported", "false")
                    service.setAttribute("android:isolatedProcess", group.isolated.toString())
                    application.appendChild(service)
                }
            }
            val output = StringWriter()
            val factory = TransformerFactory.newInstance()
            factory.setFeature(XMLConstants.FEATURE_SECURE_PROCESSING, true)
            factory.newTransformer().apply {
                setOutputProperty(OutputKeys.INDENT, "yes")
                transform(DOMSource(doc), StreamResult(output))
            }
            return output.toString()
        }
    }
}

/*
 * RosettaProcessProcessor.kt —— @RosettaProcess 的 KSP 处理器
 * (ADR-0020;红线 10:manifest 占位 service 条目只由此生成)。
 *
 * 生成纪律(禁手拼源码/手拼 XML):
 *   - provider 注册 = @AutoService(kapt 跑 auto-service 处理器生成
 *     META-INF/services,禁手写注册文件);
 *   - Kotlin 生成 = KotlinPoet(ksp 互操作);
 *   - manifest 生成 = kotlin-xml-builder。
 *
 * 对每个被注解的抽象基类 X(如 WorkerService)生成**一个文件**:
 * object `<X>Group`(名字 = 基类简单名无脑拼 Group 后缀,零识别逻辑),
 * 其内嵌全部占位子类与查找面,标识符全部派生自被注解类与注解参数:
 *   1. 嵌套子类 `Process0…Process{count-1}`(公开空类 extends X;
 *      Service 实例化要默认构造 + 非 abstract);
 *   2. of(i)= 每子类一行的 when 全量分支(编译期绑定,零反射)+
 *      Count 常量;
 *   3. manifest 注册块(进程名 `:<name>0…`,name = 注解参数;条目名
 *      = 二进制名 `<X>Group$ProcessN`;ksp arg "manifest.out" 指定
 *      输出路径,缺省不生成)。
 */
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
import javax.xml.XMLConstants
import javax.xml.parsers.DocumentBuilderFactory
import javax.xml.transform.OutputKeys
import javax.xml.transform.TransformerFactory
import javax.xml.transform.dom.DOMSource
import javax.xml.transform.stream.StreamResult

/** Android 进程名前缀合法形(manifest android:process 后缀的组成件)。 */
private val PROCESS_NAME = Regex("[a-zA-Z][a-zA-Z0-9_]*")

@AutoService(SymbolProcessorProvider::class)
class RosettaProcessProcessorProvider : SymbolProcessorProvider {
    override fun create(environment: SymbolProcessorEnvironment): SymbolProcessor =
        RosettaProcessProcessor(environment)
}

class RosettaProcessProcessor(env: SymbolProcessorEnvironment) : SymbolProcessor {
    private val cg: CodeGenerator = env.codeGenerator
    private val logger = env.logger
    private val manifestOut: String? = env.options["manifest.out"]
    private var done = false // 多轮处理只生成一轮(聚合输出,非增量)

    override fun process(resolver: Resolver): List<KSAnnotated> {
        if (done) return emptyList()
        val syms = resolver
            .getSymbolsWithAnnotation(RosettaProcess::class.java.name)
            .toList()
        if (syms.isEmpty()) return emptyList()
        done = true
        syms.filterIsInstance<KSClassDeclaration>().forEach { generate(it) }
        return emptyList()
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
            logger.error("无 @RosettaProcess 注解", decl)
            return
        }
        val args = ann.arguments.associate { it.name?.asString() to it.value }
        val count = args["count"] as? Int
        val name = args["name"] as? String
        if (count == null || count !in 1..1024) {
            logger.error("@RosettaProcess count 非法: $count(须 1..1024)", decl)
            return
        }
        if (name == null || !PROCESS_NAME.matches(name)) {
            logger.error(
                "@RosettaProcess name 非法: \"$name\"(须 ${PROCESS_NAME.pattern})", decl)
            return
        }

        val group = "${base}Group"
        generateGroup(pkg, base, group, baseClass, count, name)
        if (manifestOut != null) writeManifest(pkg, base, group, count, name)
    }

    private fun generateGroup(
        pkg: String, base: String, group: String,
        baseClass: ClassName, count: Int, name: String,
    ) {
        val obj = TypeSpec.objectBuilder(group)
            .addKdoc(
                "KSP 生成(@RosettaProcess($count, \"$name\") on $base;ADR-0020 红线 10)\n" +
                    "——统一空壳池占位子类组:槽号 ↔ 类 ↔ 进程名映射;进程名 = " +
                    ":${name}0…${count - 1}。禁手改;manifest 条目同名同生成\n(二进制名 " +
                    "$group\$ProcessN)。",
            )
            .addProperty(
                PropertySpec.builder("Count", Int::class)
                    .addModifiers(KModifier.CONST)
                    .addKdoc("占位子类总数(统一空壳池容量)")
                    .initializer("%L", count)
                    .build(),
            )
        for (i in 0 until count) {
            obj.addType(
                TypeSpec.classBuilder("Process$i")
                    .addKdoc("KSP 生成——空壳池占位子类槽 $i;进程名 = :$name$i。禁手改。")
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
            .addKdoc("占位子类(索引 0 until Count;越界 = IllegalArgumentException)")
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

    private fun writeManifest(
        pkg: String, base: String, group: String, count: Int, name: String,
    ) {
        val doc = DocumentBuilderFactory.newInstance().newDocumentBuilder().newDocument()
        val manifest = doc.createElement("manifest")
        manifest.setAttribute("xmlns:android", "http://schemas.android.com/apk/res/android")
        doc.appendChild(manifest)
        val application = doc.createElement("application")
        manifest.appendChild(application)
        for (i in 0 until count) {
            val service = doc.createElement("service")
            service.setAttribute("android:name", "$pkg.$group\$Process$i")
            service.setAttribute("android:process", ":$name$i")
            service.setAttribute("android:exported", "false")
            service.setAttribute("android:foregroundServiceType", "specialUse")
            application.appendChild(service)
        }
        val f = File(manifestOut)
        f.parentFile?.mkdirs()
        val factory = TransformerFactory.newInstance()
        factory.setFeature(XMLConstants.FEATURE_SECURE_PROCESSING, true)
        factory.newTransformer().apply {
            setOutputProperty(OutputKeys.INDENT, "yes")
            transform(DOMSource(doc), StreamResult(f))
        }
    }
}

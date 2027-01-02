package buildtools.hilt

import com.squareup.javapoet.AnnotationSpec
import com.squareup.javapoet.ClassName
import com.squareup.javapoet.CodeBlock
import com.squareup.javapoet.JavaFile
import com.squareup.javapoet.MethodSpec
import com.squareup.javapoet.ParameterizedTypeName
import com.squareup.javapoet.TypeName
import com.squareup.javapoet.TypeSpec
import com.squareup.javapoet.WildcardTypeName
import javax.lang.model.element.Modifier

/**
 * Generates a single root `@Singleton @jakarta.inject.Singleton @Component` and pruned
 * `@Subcomponent` interfaces (all implementing `GeneratedComponent`) for a Split APK, reusing
 * Hilt's standard ViewModel interfaces and wrapper modules.
 */
object FeatureComponentCodegen {
    private val DAGGER_COMPONENT = ClassName.get("dagger", "Component")
    private val DAGGER_SUBCOMPONENT = ClassName.get("dagger", "Subcomponent")
    private val DAGGER_BINDS_INSTANCE = ClassName.get("dagger", "BindsInstance")
    private val GENERATED_COMPONENT = ClassName.get("dagger.hilt.internal", "GeneratedComponent")
    private val VIEW_MODEL_COMPONENT =
        ClassName.get("dagger.hilt.android.components", "ViewModelComponent")
    private val VIEW_MODEL_COMPONENT_BUILDER =
        ClassName.get("dagger.hilt.android.internal.builders", "ViewModelComponentBuilder")
    private val VM_FACTORIES_ENTRY_POINT = ClassName.get(
        "dagger.hilt.android.internal.lifecycle",
        "HiltViewModelFactory",
        "ViewModelFactoriesEntryPoint",
    )
    private val HILT_VM_KEY_SET = ClassName.get(
        "dagger.hilt.android.internal.lifecycle",
        "HiltViewModelMap",
        "KeySet",
    )
    private val HILT_RETAINED_VM_MODULE = ClassName.get(
        "dagger.hilt.android.internal.lifecycle",
        "HiltWrapper_DefaultViewModelFactories_RetainedActivityModule",
    )
    private val HILT_VM_MODULE = ClassName.get(
        "dagger.hilt.android.internal.lifecycle",
        "HiltWrapper_HiltViewModelFactory_ViewModelModule",
    )

    private val TIER_BINDINGS: Map<HiltTier, Pair<String, ClassName>> = mapOf(
        HiltTier.SINGLETON to ("application" to ClassName.get("android.app", "Application")),
        HiltTier.ACTIVITY_RETAINED to (
            "activityRetainedLifecycle" to ClassName.get(
                "dagger.hilt.android",
                "ActivityRetainedLifecycle",
            )
            ),
        HiltTier.ACTIVITY to ("activity" to ClassName.get("android.app", "Activity")),
        HiltTier.FRAGMENT to ("fragment" to ClassName.get("androidx.fragment.app", "Fragment")),
        HiltTier.VIEW to ("view" to ClassName.get("android.view", "View")),
        HiltTier.VIEW_WITH_FRAGMENT to ("view" to ClassName.get("android.view", "View")),
        HiltTier.SERVICE to ("service" to ClassName.get("android.app", "Service")),
    )

    private val CLASS_WILDCARD: ParameterizedTypeName = ParameterizedTypeName.get(
        ClassName.get(Class::class.java),
        WildcardTypeName.subtypeOf(TypeName.OBJECT),
    )

    fun generate(model: FeatureBridgeModel): List<JavaFile> {
        val files = mutableListOf<JavaFile>()
        emitSingletonTier(model, files)
        for (tier in HiltTier.entries) {
            if (tier != HiltTier.SINGLETON && model.isTierActive(tier)) {
                emitSubcomponentTier(model, tier, files)
            }
        }
        return files
    }

    private fun emitSingletonTier(model: FeatureBridgeModel, files: MutableList<JavaFile>) {
        val tier = HiltTier.SINGLETON
        val modules = buildList {
            FeatureModuleCodegen.emitSingletonBuiltinModule(model, files)?.let(::add)
            addAll(model.modulesByTier[tier].orEmpty())
        }
        val baseBridges = model.baseEntryPointsByTier[tier].orEmpty()
        val compAnn = AnnotationSpec.builder(DAGGER_COMPONENT).apply {
            if (baseBridges.isNotEmpty()) {
                addMember("dependencies", classArrayBlock(baseBridges.map { it.className }))
            }
            if (modules.isNotEmpty()) {
                addMember("modules", classArrayBlock(modules))
            }
        }.build()

        val compClass = tier.componentClassName(model.packageName, model.bridgeName)
        val builderClass = compClass.nestedClass("Builder")
        val builderType = TypeSpec.interfaceBuilder("Builder")
            .addModifiers(Modifier.PUBLIC, Modifier.STATIC)
            .addAnnotation(DAGGER_COMPONENT.nestedClass("Builder"))
            .apply {
                addTierBindsInstance(model, tier, builderClass)
                baseBridges.forEachIndexed { idx, ep ->
                    addMethod(
                        MethodSpec.methodBuilder("baseBridge$idx")
                            .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
                            .addParameter(ep.className, "bridge")
                            .returns(builderClass)
                            .build(),
                    )
                }
                addMethod(buildMethod(compClass))
            }
            .build()

        val compType = TypeSpec.interfaceBuilder(compClass)
            .addModifiers(Modifier.PUBLIC)
            .apply {
                tier.scopeClassNames.forEach(::addAnnotation)
                addAnnotation(compAnn)
                addSuperinterface(GENERATED_COMPONENT)
                addTierSuperinterfaces(this, model, tier)
                addActiveChildBuilders(this, model, tier)
                addType(builderType)
            }
            .build()
        files += JavaFile.builder(model.packageName, compType).build()
    }

    private fun emitSubcomponentTier(
        model: FeatureBridgeModel,
        tier: HiltTier,
        files: MutableList<JavaFile>,
    ) {
        val modules = buildList {
            when (tier) {
                HiltTier.ACTIVITY_RETAINED -> if (model.needViewModel) add(HILT_RETAINED_VM_MODULE)

                HiltTier.ACTIVITY ->
                    FeatureModuleCodegen.emitActivityBuiltinModule(model, files)?.let(::add)

                HiltTier.VIEW_MODEL -> add(HILT_VM_MODULE)

                HiltTier.SINGLETON,
                HiltTier.FRAGMENT,
                HiltTier.VIEW,
                HiltTier.VIEW_WITH_FRAGMENT,
                HiltTier.SERVICE,
                -> Unit
            }
            if (tier != HiltTier.VIEW_MODEL) {
                FeatureModuleCodegen.emitLowerTierBridgeModule(model, tier, files)?.let(::add)
            }
            addAll(model.modulesByTier[tier].orEmpty())
        }

        val compClass = tier.componentClassName(model.packageName, model.bridgeName)
        val builderClass = compClass.nestedClass("Builder")
        val builderType = TypeSpec.interfaceBuilder("Builder")
            .addModifiers(Modifier.PUBLIC, Modifier.STATIC)
            .addAnnotation(DAGGER_SUBCOMPONENT.nestedClass("Builder"))
            .apply {
                if (tier == HiltTier.VIEW_MODEL) {
                    addSuperinterface(VIEW_MODEL_COMPONENT_BUILDER)
                } else {
                    addTierBindsInstance(model, tier, builderClass)
                    model.baseEntryPointsByTier[tier].orEmpty().forEachIndexed { idx, ep ->
                        addMethod(bindsInstanceMethod("baseBridge$idx", ep.className, builderClass))
                    }
                    addMethod(buildMethod(compClass))
                }
            }
            .build()

        val subcompAnn = AnnotationSpec.builder(DAGGER_SUBCOMPONENT).apply {
            if (modules.isNotEmpty()) addMember("modules", classArrayBlock(modules))
        }.build()

        val compType = TypeSpec.interfaceBuilder(compClass)
            .addModifiers(Modifier.PUBLIC)
            .apply {
                tier.scopeClassNames.forEach(::addAnnotation)
                addAnnotation(subcompAnn)
                addSuperinterface(GENERATED_COMPONENT)
                addTierSuperinterfaces(this, model, tier)
                if (tier == HiltTier.VIEW_MODEL) {
                    addSuperinterface(VIEW_MODEL_COMPONENT)
                    addSuperinterface(VM_FACTORIES_ENTRY_POINT)
                }
                if (tier == HiltTier.ACTIVITY_RETAINED && model.needViewModel) {
                    addMethod(viewModelKeySetMethod())
                }
                addActiveChildBuilders(this, model, tier)
                addType(builderType)
            }
            .build()
        files += JavaFile.builder(model.packageName, compType).build()
    }

    private fun addTierSuperinterfaces(
        builder: TypeSpec.Builder,
        model: FeatureBridgeModel,
        tier: HiltTier,
    ) {
        val seen = HashSet<String>()
        for (injector in model.injectorsByTier[tier].orEmpty()) {
            if (seen.add(injector.injectorClassName.canonicalName())) {
                builder.addSuperinterface(injector.injectorClassName)
            }
        }
        for (ep in model.entryPointsByTier[tier].orEmpty()) {
            if (seen.add(ep.canonicalName())) builder.addSuperinterface(ep)
        }
    }

    private fun addActiveChildBuilders(
        builder: TypeSpec.Builder,
        model: FeatureBridgeModel,
        parent: HiltTier,
    ) {
        for (child in HiltTier.entries) {
            if (child.parent() == parent && model.isTierActive(child)) {
                val childBuilder = child.componentClassName(model.packageName, model.bridgeName)
                    .nestedClass("Builder")
                builder.addMethod(
                    MethodSpec.methodBuilder(child.builderMethodName)
                        .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
                        .returns(childBuilder)
                        .build(),
                )
            }
        }
    }

    private fun TypeSpec.Builder.addTierBindsInstance(
        model: FeatureBridgeModel,
        tier: HiltTier,
        builderClass: ClassName,
    ) {
        if (!FeatureModuleCodegen.needsBindsInstance(model, tier)) return
        val (paramName, paramType) = TIER_BINDINGS[tier] ?: return
        addMethod(bindsInstanceMethod(paramName, paramType, builderClass))
    }

    private fun viewModelKeySetMethod(): MethodSpec =
        MethodSpec.methodBuilder("hiltViewModelKeySet")
            .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
            .addAnnotation(HILT_VM_KEY_SET)
            .returns(
                ParameterizedTypeName.get(
                    ClassName.get(Map::class.java),
                    CLASS_WILDCARD,
                    ClassName.get(Boolean::class.javaObjectType),
                ),
            )
            .build()

    private fun bindsInstanceMethod(
        name: String,
        paramType: TypeName,
        builderClass: ClassName,
    ): MethodSpec = MethodSpec.methodBuilder(name)
        .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
        .addAnnotation(DAGGER_BINDS_INSTANCE)
        .addParameter(paramType, name)
        .returns(builderClass)
        .build()

    private fun buildMethod(returnType: ClassName): MethodSpec = MethodSpec.methodBuilder("build")
        .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
        .returns(returnType)
        .build()

    private fun classArrayBlock(classes: List<ClassName>): CodeBlock = CodeBlock.builder()
        .add("{")
        .add(CodeBlock.join(classes.map { CodeBlock.of("\$T.class", it) }, ", "))
        .add("}")
        .build()
}

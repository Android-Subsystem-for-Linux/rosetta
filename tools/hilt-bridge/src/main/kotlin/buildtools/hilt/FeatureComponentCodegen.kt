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
 * Generates a single root `@Singleton @Component` and pruned `@Subcomponent` interfaces for a
 * Split APK, delegating `@Module` emission to [FeatureModuleCodegen].
 */
object FeatureComponentCodegen {
    private val DAGGER_COMPONENT = ClassName.get("dagger", "Component")
    private val DAGGER_SUBCOMPONENT = ClassName.get("dagger", "Subcomponent")
    private val DAGGER_BINDS_INSTANCE = ClassName.get("dagger", "BindsInstance")
    private val HILT_VM_MAP =
        ClassName.get("dagger.hilt.android.internal.lifecycle", "HiltViewModelMap")
    private val HILT_VM_KEY_SET = HILT_VM_MAP.nestedClass("KeySet")
    private val HILT_VM_ASSISTED_MAP =
        ClassName.get("dagger.hilt.android.internal.lifecycle", "HiltViewModelAssistedMap")
    private val JAVAX_PROVIDER = ClassName.get("javax.inject", "Provider")

    private val ANDROID_APPLICATION = ClassName.get("android.app", "Application")
    private val ANDROID_ACTIVITY = ClassName.get("android.app", "Activity")
    private val ANDROID_SERVICE = ClassName.get("android.app", "Service")
    private val ANDROID_VIEW = ClassName.get("android.view", "View")
    private val FRAGMENT = ClassName.get("androidx.fragment.app", "Fragment")
    private val VIEW_MODEL = ClassName.get("androidx.lifecycle", "ViewModel")
    private val SAVED_STATE_HANDLE = ClassName.get("androidx.lifecycle", "SavedStateHandle")
    private val ACTIVITY_RETAINED_LIFECYCLE =
        ClassName.get("dagger.hilt.android", "ActivityRetainedLifecycle")
    private val VIEW_MODEL_LIFECYCLE = ClassName.get("dagger.hilt.android", "ViewModelLifecycle")

    private val CLASS_WILDCARD: ParameterizedTypeName = ParameterizedTypeName.get(
        ClassName.get(Class::class.java),
        WildcardTypeName.subtypeOf(TypeName.OBJECT),
    )

    fun generate(model: FeatureBridgeModel, classpath: ClasspathIndex): List<JavaFile> {
        val files = mutableListOf<JavaFile>()
        emitSingletonTier(model, files)
        if (model.needActivityRetained) {
            emitActivityRetainedTier(model, classpath, files)
        }
        if (model.needActivity) {
            emitActivityTier(model, classpath, files)
        }
        if (model.needViewModel) {
            emitViewModelTier(model, files)
        }
        if (model.needFragment) {
            emitFragmentTier(model, classpath, files)
        }
        if (model.needView) {
            emitViewTier(model, HiltTier.VIEW, classpath, files)
        }
        if (model.needViewWithFragment) {
            emitViewTier(model, HiltTier.VIEW_WITH_FRAGMENT, classpath, files)
        }
        if (model.needService) {
            emitServiceTier(model, classpath, files)
        }
        return files
    }

    private fun emitSingletonTier(model: FeatureBridgeModel, files: MutableList<JavaFile>) {
        val tier = HiltTier.SINGLETON
        val modules = mutableListOf<ClassName>()
        FeatureModuleCodegen.emitSingletonBuiltinModule(model, files)?.let { modules += it }
        modules += model.modulesByTier[tier].orEmpty()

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
                if (FeatureModuleCodegen.needsApplicationBindsInstance(model)) {
                    addMethod(
                        bindsInstanceMethod("application", ANDROID_APPLICATION, builderClass),
                    )
                }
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
            .addAnnotation(tier.scopeClassName)
            .addAnnotation(compAnn)
            .apply {
                addTierSuperinterfaces(this, model, tier)
                if (model.needActivityRetained) {
                    addMethod(subcomponentBuilderMethod(model, HiltTier.ACTIVITY_RETAINED))
                }
                if (model.needService) {
                    addMethod(subcomponentBuilderMethod(model, HiltTier.SERVICE))
                }
                addType(builderType)
            }
            .build()
        files += JavaFile.builder(model.packageName, compType).build()
    }

    private fun emitActivityRetainedTier(
        model: FeatureBridgeModel,
        classpath: ClasspathIndex,
        files: MutableList<JavaFile>,
    ) {
        val tier = HiltTier.ACTIVITY_RETAINED
        val modules = mutableListOf<ClassName>()
        FeatureModuleCodegen.emitActivityRetainedBuiltinModule(model, files)?.let { modules += it }
        FeatureModuleCodegen.emitLowerTierBridgeModule(model, tier, classpath, files)
            ?.let { modules += it }
        modules += model.modulesByTier[tier].orEmpty()

        val compClass = tier.componentClassName(model.packageName, model.bridgeName)
        val builderClass = compClass.nestedClass("Builder")
        val builderType = subcomponentBuilderType(model, tier, builderClass) {
            if (FeatureModuleCodegen.needsRetainedLifecycleBindsInstance(model)) {
                addMethod(
                    bindsInstanceMethod(
                        "activityRetainedLifecycle",
                        ACTIVITY_RETAINED_LIFECYCLE,
                        builderClass,
                    ),
                )
            }
        }

        val compType = TypeSpec.interfaceBuilder(compClass)
            .addModifiers(Modifier.PUBLIC)
            .addAnnotation(tier.scopeClassName)
            .addAnnotation(subcomponentAnnotation(modules))
            .apply {
                addTierSuperinterfaces(this, model, tier)
                if (model.needActivity) {
                    addMethod(subcomponentBuilderMethod(model, HiltTier.ACTIVITY))
                }
                if (model.needViewModel) {
                    val keySetMapType = ParameterizedTypeName.get(
                        ClassName.get(Map::class.java),
                        CLASS_WILDCARD,
                        ClassName.get(Boolean::class.javaObjectType),
                    )
                    addMethod(
                        MethodSpec.methodBuilder("hiltViewModelKeySet")
                            .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
                            .addAnnotation(HILT_VM_KEY_SET)
                            .returns(keySetMapType)
                            .build(),
                    )
                    addMethod(subcomponentBuilderMethod(model, HiltTier.VIEW_MODEL))
                }
                addType(builderType)
            }
            .build()
        files += JavaFile.builder(model.packageName, compType).build()
    }

    private fun emitActivityTier(
        model: FeatureBridgeModel,
        classpath: ClasspathIndex,
        files: MutableList<JavaFile>,
    ) {
        val tier = HiltTier.ACTIVITY
        val modules = mutableListOf<ClassName>()
        FeatureModuleCodegen.emitActivityBuiltinModule(model, files)?.let { modules += it }
        FeatureModuleCodegen.emitLowerTierBridgeModule(model, tier, classpath, files)
            ?.let { modules += it }
        modules += model.modulesByTier[tier].orEmpty()

        val compClass = tier.componentClassName(model.packageName, model.bridgeName)
        val builderClass = compClass.nestedClass("Builder")
        val builderType = subcomponentBuilderType(model, tier, builderClass) {
            if (FeatureModuleCodegen.needsActivityBindsInstance(model)) {
                addMethod(bindsInstanceMethod("activity", ANDROID_ACTIVITY, builderClass))
            }
        }

        val compType = TypeSpec.interfaceBuilder(compClass)
            .addModifiers(Modifier.PUBLIC)
            .addAnnotation(tier.scopeClassName)
            .addAnnotation(subcomponentAnnotation(modules))
            .apply {
                addTierSuperinterfaces(this, model, tier)
                if (model.needFragment) {
                    addMethod(subcomponentBuilderMethod(model, HiltTier.FRAGMENT))
                }
                if (model.needView) {
                    addMethod(subcomponentBuilderMethod(model, HiltTier.VIEW))
                }
                addType(builderType)
            }
            .build()
        files += JavaFile.builder(model.packageName, compType).build()
    }

    private fun emitViewModelTier(model: FeatureBridgeModel, files: MutableList<JavaFile>) {
        val tier = HiltTier.VIEW_MODEL
        val modules = mutableListOf(
            FeatureModuleCodegen.emitViewModelBuiltinModule(model, files),
        )
        modules += model.modulesByTier[tier].orEmpty()

        val compClass = tier.componentClassName(model.packageName, model.bridgeName)
        val builderClass = compClass.nestedClass("Builder")
        val builderType = subcomponentBuilderType(model, tier, builderClass) {
            addMethod(bindsInstanceMethod("savedStateHandle", SAVED_STATE_HANDLE, builderClass))
            addMethod(
                bindsInstanceMethod("viewModelLifecycle", VIEW_MODEL_LIFECYCLE, builderClass),
            )
        }

        val vmProviderMapType = ParameterizedTypeName.get(
            ClassName.get(Map::class.java),
            CLASS_WILDCARD,
            ParameterizedTypeName.get(JAVAX_PROVIDER, VIEW_MODEL),
        )
        val vmAssistedMapType = ParameterizedTypeName.get(
            ClassName.get(Map::class.java),
            CLASS_WILDCARD,
            TypeName.OBJECT,
        )
        val compType = TypeSpec.interfaceBuilder(compClass)
            .addModifiers(Modifier.PUBLIC)
            .addAnnotation(tier.scopeClassName)
            .addAnnotation(subcomponentAnnotation(modules))
            .apply {
                addTierSuperinterfaces(this, model, tier)
                addMethod(
                    MethodSpec.methodBuilder("hiltViewModelMap")
                        .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
                        .addAnnotation(HILT_VM_MAP)
                        .returns(vmProviderMapType)
                        .build(),
                )
                addMethod(
                    MethodSpec.methodBuilder("hiltViewModelAssistedMap")
                        .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
                        .addAnnotation(HILT_VM_ASSISTED_MAP)
                        .returns(vmAssistedMapType)
                        .build(),
                )
                addType(builderType)
            }
            .build()
        files += JavaFile.builder(model.packageName, compType).build()
    }

    private fun emitFragmentTier(
        model: FeatureBridgeModel,
        classpath: ClasspathIndex,
        files: MutableList<JavaFile>,
    ) {
        val tier = HiltTier.FRAGMENT
        val modules = mutableListOf<ClassName>()
        FeatureModuleCodegen.emitLowerTierBridgeModule(model, tier, classpath, files)
            ?.let { modules += it }
        modules += model.modulesByTier[tier].orEmpty()

        val compClass = tier.componentClassName(model.packageName, model.bridgeName)
        val builderClass = compClass.nestedClass("Builder")
        val builderType = subcomponentBuilderType(model, tier, builderClass) {
            if (FeatureModuleCodegen.needsFragmentBindsInstance(model)) {
                addMethod(bindsInstanceMethod("fragment", FRAGMENT, builderClass))
            }
        }

        val compType = TypeSpec.interfaceBuilder(compClass)
            .addModifiers(Modifier.PUBLIC)
            .addAnnotation(tier.scopeClassName)
            .addAnnotation(subcomponentAnnotation(modules))
            .apply {
                addTierSuperinterfaces(this, model, tier)
                if (model.needViewWithFragment) {
                    addMethod(subcomponentBuilderMethod(model, HiltTier.VIEW_WITH_FRAGMENT))
                }
                addType(builderType)
            }
            .build()
        files += JavaFile.builder(model.packageName, compType).build()
    }

    private fun emitViewTier(
        model: FeatureBridgeModel,
        tier: HiltTier,
        classpath: ClasspathIndex,
        files: MutableList<JavaFile>,
    ) {
        val modules = mutableListOf<ClassName>()
        FeatureModuleCodegen.emitLowerTierBridgeModule(model, tier, classpath, files)
            ?.let { modules += it }
        modules += model.modulesByTier[tier].orEmpty()

        val compClass = tier.componentClassName(model.packageName, model.bridgeName)
        val builderClass = compClass.nestedClass("Builder")
        val builderType = subcomponentBuilderType(model, tier, builderClass) {
            if (FeatureModuleCodegen.needsViewBindsInstance(model, tier)) {
                addMethod(bindsInstanceMethod("view", ANDROID_VIEW, builderClass))
            }
        }

        val compType = TypeSpec.interfaceBuilder(compClass)
            .addModifiers(Modifier.PUBLIC)
            .addAnnotation(tier.scopeClassName)
            .addAnnotation(subcomponentAnnotation(modules))
            .apply {
                addTierSuperinterfaces(this, model, tier)
                addType(builderType)
            }
            .build()
        files += JavaFile.builder(model.packageName, compType).build()
    }

    private fun emitServiceTier(
        model: FeatureBridgeModel,
        classpath: ClasspathIndex,
        files: MutableList<JavaFile>,
    ) {
        val tier = HiltTier.SERVICE
        val modules = mutableListOf<ClassName>()
        FeatureModuleCodegen.emitLowerTierBridgeModule(model, tier, classpath, files)
            ?.let { modules += it }
        modules += model.modulesByTier[tier].orEmpty()

        val compClass = tier.componentClassName(model.packageName, model.bridgeName)
        val builderClass = compClass.nestedClass("Builder")
        val builderType = subcomponentBuilderType(model, tier, builderClass) {
            if (FeatureModuleCodegen.needsServiceBindsInstance(model)) {
                addMethod(bindsInstanceMethod("service", ANDROID_SERVICE, builderClass))
            }
        }

        val compType = TypeSpec.interfaceBuilder(compClass)
            .addModifiers(Modifier.PUBLIC)
            .addAnnotation(tier.scopeClassName)
            .addAnnotation(subcomponentAnnotation(modules))
            .apply {
                addTierSuperinterfaces(this, model, tier)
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
            if (seen.add(ep.canonicalName())) {
                builder.addSuperinterface(ep)
            }
        }
    }

    private fun subcomponentBuilderType(
        model: FeatureBridgeModel,
        tier: HiltTier,
        builderClass: ClassName,
        extra: TypeSpec.Builder.() -> Unit,
    ): TypeSpec {
        val compClass = tier.componentClassName(model.packageName, model.bridgeName)
        val typeBuilder = TypeSpec.interfaceBuilder("Builder")
            .addModifiers(Modifier.PUBLIC, Modifier.STATIC)
            .addAnnotation(DAGGER_SUBCOMPONENT.nestedClass("Builder"))
        typeBuilder.extra()
        model.baseEntryPointsByTier[tier].orEmpty().forEachIndexed { idx, ep ->
            typeBuilder.addMethod(bindsInstanceMethod("baseBridge$idx", ep.className, builderClass))
        }
        typeBuilder.addMethod(buildMethod(compClass))
        return typeBuilder.build()
    }

    private fun subcomponentAnnotation(modules: List<ClassName>): AnnotationSpec =
        AnnotationSpec.builder(DAGGER_SUBCOMPONENT).apply {
            if (modules.isNotEmpty()) {
                addMember("modules", classArrayBlock(modules))
            }
        }.build()

    private fun subcomponentBuilderMethod(
        model: FeatureBridgeModel,
        childTier: HiltTier,
    ): MethodSpec {
        val childBuilder = childTier.componentClassName(model.packageName, model.bridgeName)
            .nestedClass("Builder")
        return MethodSpec.methodBuilder(childTier.builderMethodName)
            .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
            .returns(childBuilder)
            .build()
    }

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

    private fun classArrayBlock(classes: List<ClassName>): CodeBlock {
        val items = classes.map { CodeBlock.of("\$T.class", it) }
        return CodeBlock.builder()
            .add("{")
            .add(CodeBlock.join(items, ", "))
            .add("}")
            .build()
    }
}

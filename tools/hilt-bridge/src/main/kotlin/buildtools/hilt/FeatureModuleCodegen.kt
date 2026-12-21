package buildtools.hilt

import com.squareup.javapoet.ClassName
import com.squareup.javapoet.JavaFile
import com.squareup.javapoet.MethodSpec
import com.squareup.javapoet.ParameterSpec
import com.squareup.javapoet.ParameterizedTypeName
import com.squareup.javapoet.TypeName
import com.squareup.javapoet.TypeSpec
import com.squareup.javapoet.WildcardTypeName
import javax.lang.model.element.Modifier

/**
 * Emits `@DisableInstallInCheck` Dagger `@Module` classes for Split APK component tiers:
 * - Hilt built-in binding modules (deduplicated against `base_entry_points`)
 * - Lower-tier base-bridge forwarding modules
 * - `@HiltViewModelMap` / `@HiltViewModelAssistedMap` / `@HiltViewModelMap.KeySet` `@Multibinds`
 */
object FeatureModuleCodegen {
    private val DAGGER_MODULE = ClassName.get("dagger", "Module")
    private val DAGGER_PROVIDES = ClassName.get("dagger", "Provides")
    private val DAGGER_MULTIBINDS = ClassName.get("dagger.multibindings", "Multibinds")
    private val DISABLE_INSTALL_IN_CHECK =
        ClassName.get("dagger.hilt.migration", "DisableInstallInCheck")
    private val APPLICATION_CONTEXT =
        ClassName.get("dagger.hilt.android.qualifiers", "ApplicationContext")
    private val ACTIVITY_CONTEXT =
        ClassName.get("dagger.hilt.android.qualifiers", "ActivityContext")
    private val HILT_VM_MAP =
        ClassName.get("dagger.hilt.android.internal.lifecycle", "HiltViewModelMap")
    private val HILT_VM_KEY_SET = HILT_VM_MAP.nestedClass("KeySet")
    private val HILT_VM_ASSISTED_MAP =
        ClassName.get("dagger.hilt.android.internal.lifecycle", "HiltViewModelAssistedMap")

    private val ANDROID_APPLICATION = ClassName.get("android.app", "Application")
    private val ANDROID_CONTEXT = ClassName.get("android.content", "Context")
    private val ANDROID_ACTIVITY = ClassName.get("android.app", "Activity")
    private val FRAGMENT_ACTIVITY = ClassName.get("androidx.fragment.app", "FragmentActivity")
    private val VIEW_MODEL = ClassName.get("androidx.lifecycle", "ViewModel")

    private val CLASS_WILDCARD: ParameterizedTypeName = ParameterizedTypeName.get(
        ClassName.get(Class::class.java),
        WildcardTypeName.subtypeOf(TypeName.OBJECT),
    )

    private val KEY_APPLICATION = FeatureBridgeModel.BindingKey(
        emptySet(),
        "android.app.Application",
    )
    private val KEY_APP_CONTEXT = FeatureBridgeModel.BindingKey(
        setOf("@dagger.hilt.android.qualifiers.ApplicationContext"),
        "android.content.Context",
    )
    private val KEY_RETAINED_LIFECYCLE = FeatureBridgeModel.BindingKey(
        emptySet(),
        "dagger.hilt.android.ActivityRetainedLifecycle",
    )
    private val KEY_ACTIVITY = FeatureBridgeModel.BindingKey(emptySet(), "android.app.Activity")
    private val KEY_ACTIVITY_CONTEXT = FeatureBridgeModel.BindingKey(
        setOf("@dagger.hilt.android.qualifiers.ActivityContext"),
        "android.content.Context",
    )
    private val KEY_FRAGMENT_ACTIVITY = FeatureBridgeModel.BindingKey(
        emptySet(),
        "androidx.fragment.app.FragmentActivity",
    )
    private val KEY_FRAGMENT = FeatureBridgeModel.BindingKey(
        emptySet(),
        "androidx.fragment.app.Fragment",
    )
    private val KEY_VIEW = FeatureBridgeModel.BindingKey(emptySet(), "android.view.View")
    private val KEY_SERVICE = FeatureBridgeModel.BindingKey(emptySet(), "android.app.Service")

    fun needsApplicationBindsInstance(model: FeatureBridgeModel): Boolean =
        KEY_APPLICATION !in model.exposedBaseKeys(HiltTier.SINGLETON)

    fun needsRetainedLifecycleBindsInstance(model: FeatureBridgeModel): Boolean =
        KEY_RETAINED_LIFECYCLE !in model.exposedBaseKeys(
            HiltTier.SINGLETON,
            HiltTier.ACTIVITY_RETAINED,
        )

    fun needsActivityBindsInstance(model: FeatureBridgeModel): Boolean =
        KEY_ACTIVITY !in model.exposedBaseKeys(
            HiltTier.SINGLETON,
            HiltTier.ACTIVITY_RETAINED,
            HiltTier.ACTIVITY,
        )

    fun needsFragmentBindsInstance(model: FeatureBridgeModel): Boolean =
        KEY_FRAGMENT !in model.exposedBaseKeys(
            HiltTier.SINGLETON,
            HiltTier.ACTIVITY_RETAINED,
            HiltTier.ACTIVITY,
            HiltTier.FRAGMENT,
        )

    fun needsViewBindsInstance(model: FeatureBridgeModel, tier: HiltTier): Boolean {
        val ancestors = if (tier == HiltTier.VIEW_WITH_FRAGMENT) {
            arrayOf(
                HiltTier.SINGLETON,
                HiltTier.ACTIVITY_RETAINED,
                HiltTier.ACTIVITY,
                HiltTier.FRAGMENT,
                HiltTier.VIEW_WITH_FRAGMENT,
            )
        } else {
            arrayOf(
                HiltTier.SINGLETON,
                HiltTier.ACTIVITY_RETAINED,
                HiltTier.ACTIVITY,
                HiltTier.VIEW,
            )
        }
        return KEY_VIEW !in model.exposedBaseKeys(*ancestors)
    }

    fun needsServiceBindsInstance(model: FeatureBridgeModel): Boolean =
        KEY_SERVICE !in model.exposedBaseKeys(HiltTier.SINGLETON, HiltTier.SERVICE)

    fun emitSingletonBuiltinModule(
        model: FeatureBridgeModel,
        files: MutableList<JavaFile>,
    ): ClassName? {
        if (KEY_APP_CONTEXT in model.exposedBaseKeys(HiltTier.SINGLETON)) return null
        val builtinName = HiltTier.SINGLETON.builtinModuleClassName(
            model.packageName,
            model.bridgeName,
        )
        val builtinType = TypeSpec.classBuilder(builtinName)
            .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
            .addAnnotation(DAGGER_MODULE)
            .addAnnotation(DISABLE_INSTALL_IN_CHECK)
            .addMethod(MethodSpec.constructorBuilder().addModifiers(Modifier.PRIVATE).build())
            .addMethod(
                MethodSpec.methodBuilder("provideApplicationContext")
                    .addModifiers(Modifier.PUBLIC, Modifier.STATIC)
                    .addAnnotation(DAGGER_PROVIDES)
                    .addAnnotation(APPLICATION_CONTEXT)
                    .addParameter(ANDROID_APPLICATION, "application")
                    .returns(ANDROID_CONTEXT)
                    .addStatement("return application")
                    .build(),
            )
            .build()
        files += JavaFile.builder(model.packageName, builtinType).build()
        return builtinName
    }

    fun emitActivityRetainedBuiltinModule(
        model: FeatureBridgeModel,
        files: MutableList<JavaFile>,
    ): ClassName? {
        if (!model.needViewModel) return null
        val builtinName = HiltTier.ACTIVITY_RETAINED.builtinModuleClassName(
            model.packageName,
            model.bridgeName,
        )
        val keySetMapType = ParameterizedTypeName.get(
            ClassName.get(Map::class.java),
            CLASS_WILDCARD,
            ClassName.get(Boolean::class.javaObjectType),
        )
        val builtinType = TypeSpec.interfaceBuilder(builtinName)
            .addModifiers(Modifier.PUBLIC)
            .addAnnotation(DAGGER_MODULE)
            .addAnnotation(DISABLE_INSTALL_IN_CHECK)
            .addMethod(
                MethodSpec.methodBuilder("hiltViewModelKeySet")
                    .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
                    .addAnnotation(DAGGER_MULTIBINDS)
                    .addAnnotation(HILT_VM_KEY_SET)
                    .returns(keySetMapType)
                    .build(),
            )
            .build()
        files += JavaFile.builder(model.packageName, builtinType).build()
        return builtinName
    }

    fun emitActivityBuiltinModule(
        model: FeatureBridgeModel,
        files: MutableList<JavaFile>,
    ): ClassName? {
        val ancestorKeys = model.exposedBaseKeys(
            HiltTier.SINGLETON,
            HiltTier.ACTIVITY_RETAINED,
            HiltTier.ACTIVITY,
        )
        val needActContext = KEY_ACTIVITY_CONTEXT !in ancestorKeys
        val needFragActivity = KEY_FRAGMENT_ACTIVITY !in ancestorKeys
        if (!needActContext && !needFragActivity) return null

        val builtinName = HiltTier.ACTIVITY.builtinModuleClassName(
            model.packageName,
            model.bridgeName,
        )
        val builtinBuilder = TypeSpec.classBuilder(builtinName)
            .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
            .addAnnotation(DAGGER_MODULE)
            .addAnnotation(DISABLE_INSTALL_IN_CHECK)
            .addMethod(MethodSpec.constructorBuilder().addModifiers(Modifier.PRIVATE).build())

        if (needActContext) {
            builtinBuilder.addMethod(
                MethodSpec.methodBuilder("provideActivityContext")
                    .addModifiers(Modifier.PUBLIC, Modifier.STATIC)
                    .addAnnotation(DAGGER_PROVIDES)
                    .addAnnotation(ACTIVITY_CONTEXT)
                    .addParameter(ANDROID_ACTIVITY, "activity")
                    .returns(ANDROID_CONTEXT)
                    .addStatement("return activity")
                    .build(),
            )
        }
        if (needFragActivity) {
            builtinBuilder.addMethod(
                MethodSpec.methodBuilder("provideFragmentActivity")
                    .addModifiers(Modifier.PUBLIC, Modifier.STATIC)
                    .addAnnotation(DAGGER_PROVIDES)
                    .addParameter(ANDROID_ACTIVITY, "activity")
                    .returns(FRAGMENT_ACTIVITY)
                    .beginControlFlow("if (activity instanceof \$T)", FRAGMENT_ACTIVITY)
                    .addStatement("return (\$T) activity", FRAGMENT_ACTIVITY)
                    .endControlFlow()
                    .addStatement(
                        "throw new \$T(\$S + activity.getClass().getName())",
                        IllegalStateException::class.java,
                        "Expected FragmentActivity, got ",
                    )
                    .build(),
            )
        }
        files += JavaFile.builder(model.packageName, builtinBuilder.build()).build()
        return builtinName
    }

    fun emitViewModelBuiltinModule(
        model: FeatureBridgeModel,
        files: MutableList<JavaFile>,
    ): ClassName {
        val builtinName = HiltTier.VIEW_MODEL.builtinModuleClassName(
            model.packageName,
            model.bridgeName,
        )
        val vmMapMultibindType = ParameterizedTypeName.get(
            ClassName.get(Map::class.java),
            CLASS_WILDCARD,
            VIEW_MODEL,
        )
        val vmAssistedMapType = ParameterizedTypeName.get(
            ClassName.get(Map::class.java),
            CLASS_WILDCARD,
            TypeName.OBJECT,
        )
        val builtinType = TypeSpec.interfaceBuilder(builtinName)
            .addModifiers(Modifier.PUBLIC)
            .addAnnotation(DAGGER_MODULE)
            .addAnnotation(DISABLE_INSTALL_IN_CHECK)
            .addMethod(
                MethodSpec.methodBuilder("hiltViewModelMap")
                    .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
                    .addAnnotation(DAGGER_MULTIBINDS)
                    .addAnnotation(HILT_VM_MAP)
                    .returns(vmMapMultibindType)
                    .build(),
            )
            .addMethod(
                MethodSpec.methodBuilder("hiltViewModelAssistedMap")
                    .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
                    .addAnnotation(DAGGER_MULTIBINDS)
                    .addAnnotation(HILT_VM_ASSISTED_MAP)
                    .returns(vmAssistedMapType)
                    .build(),
            )
            .build()
        files += JavaFile.builder(model.packageName, builtinType).build()
        return builtinName
    }

    fun emitLowerTierBridgeModule(
        model: FeatureBridgeModel,
        tier: HiltTier,
        classpath: ClasspathIndex,
        files: MutableList<JavaFile>,
    ): ClassName? {
        val bridges = model.baseEntryPointsByTier[tier].orEmpty()
        if (bridges.isEmpty()) return null

        val moduleName = tier.bridgeModuleClassName(model.packageName, model.bridgeName)
        val typeBuilder = TypeSpec.classBuilder(moduleName)
            .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
            .addAnnotation(DAGGER_MODULE)
            .addAnnotation(DISABLE_INSTALL_IN_CHECK)
            .addMethod(MethodSpec.constructorBuilder().addModifiers(Modifier.PRIVATE).build())

        bridges.forEachIndexed { bridgeIdx, bridge ->
            for (method in bridge.methods) {
                val methodBuilder = MethodSpec.methodBuilder("provide_${bridgeIdx}_${method.name}")
                    .addModifiers(Modifier.PUBLIC, Modifier.STATIC)
                    .addAnnotation(DAGGER_PROVIDES)
                    .addParameter(ParameterSpec.builder(bridge.className, "bridge").build())
                    .returns(method.returnType)
                    .addStatement("return bridge.\$L()", method.name)
                for (qualifier in method.qualifiers) {
                    methodBuilder.addAnnotation(qualifier.toAnnotationSpec(classpath))
                }
                typeBuilder.addMethod(methodBuilder.build())
            }
        }
        files += JavaFile.builder(model.packageName, typeBuilder.build()).build()
        return moduleName
    }
}

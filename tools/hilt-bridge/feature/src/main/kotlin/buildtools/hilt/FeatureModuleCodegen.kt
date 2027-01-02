package buildtools.hilt

import com.squareup.javapoet.ClassName
import com.squareup.javapoet.JavaFile
import com.squareup.javapoet.MethodSpec
import com.squareup.javapoet.ParameterSpec
import com.squareup.javapoet.TypeSpec
import javax.lang.model.element.Modifier

/**
 * Emits `@DisableInstallInCheck` Dagger `@Module` classes for Split APK component tiers:
 * - Hilt built-in binding modules (deduplicated against `base_entry_points`)
 * - Lower-tier base-bridge forwarding modules (unwrapping `Provider<T>`/`Lazy<T>` via `.get()`)
 */
object FeatureModuleCodegen {
    private val DAGGER_MODULE = ClassName.get("dagger", "Module")
    private val DAGGER_PROVIDES = ClassName.get("dagger", "Provides")
    private val DISABLE_INSTALL_IN_CHECK =
        ClassName.get("dagger.hilt.migration", "DisableInstallInCheck")
    private val APPLICATION_CONTEXT =
        ClassName.get("dagger.hilt.android.qualifiers", "ApplicationContext")
    private val ACTIVITY_CONTEXT =
        ClassName.get("dagger.hilt.android.qualifiers", "ActivityContext")

    private val ANDROID_APPLICATION = ClassName.get("android.app", "Application")
    private val ANDROID_CONTEXT = ClassName.get("android.content", "Context")
    private val ANDROID_ACTIVITY = ClassName.get("android.app", "Activity")
    private val FRAGMENT_ACTIVITY = ClassName.get("androidx.fragment.app", "FragmentActivity")

    private val KEY_APP_CONTEXT = FeatureBridgeModel.BindingKey(
        setOf("@dagger.hilt.android.qualifiers.ApplicationContext"),
        "android.content.Context",
    )
    private val KEY_ACTIVITY_CONTEXT = FeatureBridgeModel.BindingKey(
        setOf("@dagger.hilt.android.qualifiers.ActivityContext"),
        "android.content.Context",
    )
    private val KEY_FRAGMENT_ACTIVITY = FeatureBridgeModel.BindingKey(
        emptySet(),
        "androidx.fragment.app.FragmentActivity",
    )

    private val BINDS_INSTANCE_KEYS = mapOf(
        HiltTier.SINGLETON to FeatureBridgeModel.BindingKey(emptySet(), "android.app.Application"),
        HiltTier.ACTIVITY_RETAINED to FeatureBridgeModel.BindingKey(
            emptySet(),
            "dagger.hilt.android.ActivityRetainedLifecycle",
        ),
        HiltTier.ACTIVITY to FeatureBridgeModel.BindingKey(emptySet(), "android.app.Activity"),
        HiltTier.FRAGMENT to FeatureBridgeModel.BindingKey(
            emptySet(),
            "androidx.fragment.app.Fragment",
        ),
        HiltTier.VIEW to FeatureBridgeModel.BindingKey(emptySet(), "android.view.View"),
        HiltTier.VIEW_WITH_FRAGMENT to FeatureBridgeModel.BindingKey(
            emptySet(),
            "android.view.View",
        ),
        HiltTier.SERVICE to FeatureBridgeModel.BindingKey(emptySet(), "android.app.Service"),
    )

    fun needsBindsInstance(model: FeatureBridgeModel, tier: HiltTier): Boolean {
        val key = BINDS_INSTANCE_KEYS[tier] ?: return false
        return key !in model.exposedBaseKeys(tier)
    }

    fun emitSingletonBuiltinModule(
        model: FeatureBridgeModel,
        files: MutableList<JavaFile>,
    ): ClassName? {
        if (KEY_APP_CONTEXT in model.exposedBaseKeys(HiltTier.SINGLETON)) return null
        val builtinName = HiltTier.SINGLETON.builtinModuleClassName(
            model.packageName,
            model.bridgeName,
        )
        val type = staticModuleBuilder(builtinName)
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
        files += JavaFile.builder(model.packageName, type).build()
        return builtinName
    }

    fun emitActivityBuiltinModule(
        model: FeatureBridgeModel,
        files: MutableList<JavaFile>,
    ): ClassName? {
        val exposed = model.exposedBaseKeys(HiltTier.ACTIVITY)
        val needActContext = KEY_ACTIVITY_CONTEXT !in exposed
        val needFragActivity = KEY_FRAGMENT_ACTIVITY !in exposed
        if (!needActContext && !needFragActivity) return null

        val builtinName = HiltTier.ACTIVITY.builtinModuleClassName(
            model.packageName,
            model.bridgeName,
        )
        val builder = staticModuleBuilder(builtinName)
        if (needActContext) {
            builder.addMethod(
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
            builder.addMethod(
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
        files += JavaFile.builder(model.packageName, builder.build()).build()
        return builtinName
    }

    fun emitLowerTierBridgeModule(
        model: FeatureBridgeModel,
        tier: HiltTier,
        files: MutableList<JavaFile>,
    ): ClassName? {
        val bridges = model.baseEntryPointsByTier[tier].orEmpty()
        if (bridges.isEmpty()) return null
        val moduleName = tier.bridgeModuleClassName(model.packageName, model.bridgeName)
        val builder = staticModuleBuilder(moduleName)
        bridges.forEachIndexed { idx, bridge ->
            for (method in bridge.methods) {
                val methodBuilder = MethodSpec.methodBuilder("provide_${idx}_${method.name}")
                    .addModifiers(Modifier.PUBLIC, Modifier.STATIC)
                    .addAnnotation(DAGGER_PROVIDES)
                    .addParameter(ParameterSpec.builder(bridge.className, "bridge").build())
                    .returns(method.providedType)
                when (method.unwrapKind) {
                    FeatureBridgeModel.UnwrapKind.NONE ->
                        methodBuilder.addStatement("return bridge.\$L()", method.name)

                    FeatureBridgeModel.UnwrapKind.PROVIDER_OR_LAZY ->
                        methodBuilder.addStatement("return bridge.\$L().get()", method.name)
                }
                method.qualifiers.forEach(methodBuilder::addAnnotation)
                builder.addMethod(methodBuilder.build())
            }
        }
        files += JavaFile.builder(model.packageName, builder.build()).build()
        return moduleName
    }

    private fun staticModuleBuilder(name: ClassName): TypeSpec.Builder = TypeSpec.classBuilder(name)
        .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
        .addAnnotation(DAGGER_MODULE)
        .addAnnotation(DISABLE_INSTALL_IN_CHECK)
        .addMethod(MethodSpec.constructorBuilder().addModifiers(Modifier.PRIVATE).build())
}

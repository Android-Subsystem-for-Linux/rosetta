package buildtools.hilt

import com.squareup.javapoet.ClassName
import com.squareup.javapoet.FieldSpec
import com.squareup.javapoet.JavaFile
import com.squareup.javapoet.MethodSpec
import com.squareup.javapoet.ParameterizedTypeName
import com.squareup.javapoet.TypeName
import com.squareup.javapoet.TypeSpec
import java.util.concurrent.ConcurrentHashMap
import java.util.function.Supplier
import javax.lang.model.element.Modifier

/**
 * Generates `<Name>HiltContributor` implementing the caller-configured SPI interface with
 * deterministic lifecycle-bound `ConcurrentHashMap` caching and injector dispatch across all
 * active Hilt component tiers.
 */
object FeatureContributorCodegen {
    private val ENTRY_POINTS = ClassName.get("dagger.hilt", "EntryPoints")
    private val ACTIVITY_RETAINED_LIFECYCLE =
        ClassName.get("dagger.hilt.android", "ActivityRetainedLifecycle")
    private val LIFECYCLE = ClassName.get("androidx.lifecycle", "Lifecycle")
    private val LIFECYCLE_OWNER = ClassName.get("androidx.lifecycle", "LifecycleOwner")
    private val LIFECYCLE_EVENT_OBSERVER =
        ClassName.get("androidx.lifecycle", "LifecycleEventObserver")
    private val ANDROID_APPLICATION = ClassName.get("android.app", "Application")
    private val ANDROID_ACTIVITY = ClassName.get("android.app", "Activity")
    private val ANDROID_SERVICE = ClassName.get("android.app", "Service")
    private val ANDROID_VIEW = ClassName.get("android.view", "View")
    private val FRAGMENT = ClassName.get("androidx.fragment.app", "Fragment")

    fun contributorClassName(model: FeatureBridgeModel): ClassName =
        ClassName.get(model.packageName, "${model.bridgeName}HiltContributor")

    fun generate(model: FeatureBridgeModel): JavaFile {
        val className = contributorClassName(model)
        val typeBuilder = TypeSpec.classBuilder(className)
            .addModifiers(Modifier.PUBLIC, Modifier.FINAL)
            .addSuperinterface(model.contributorInterface)
            .addMethod(MethodSpec.constructorBuilder().addModifiers(Modifier.PUBLIC).build())

        addCacheFields(typeBuilder, model)
        typeBuilder.addMethod(buildInjectMethod(model))
        if (model.needViewModel) {
            typeBuilder.addMethod(FeatureViewModelCodegen.buildCreateViewModelMethod(model))
            typeBuilder.addMethod(FeatureViewModelCodegen.buildInstantiateViewModelMethod(model))
        }
        addComponentAccessors(typeBuilder, model)

        return JavaFile.builder(model.packageName, typeBuilder.build()).build()
    }

    private fun addCacheFields(builder: TypeSpec.Builder, model: FeatureBridgeModel) {
        builder.addField(
            cacheMapField(
                "singletonComponents",
                TypeName.OBJECT,
                HiltTier.SINGLETON.componentClassName(model.packageName, model.bridgeName),
            ),
        )
        if (model.needActivityRetained) {
            builder.addField(
                cacheMapField(
                    "retainedComponents",
                    ACTIVITY_RETAINED_LIFECYCLE,
                    HiltTier.ACTIVITY_RETAINED.componentClassName(
                        model.packageName,
                        model.bridgeName,
                    ),
                ),
            )
        }
        if (model.needActivity) {
            builder.addField(
                cacheMapField(
                    "activityComponents",
                    TypeName.OBJECT,
                    HiltTier.ACTIVITY.componentClassName(model.packageName, model.bridgeName),
                ),
            )
        }
        if (model.needFragment) {
            builder.addField(
                cacheMapField(
                    "fragmentComponents",
                    TypeName.OBJECT,
                    HiltTier.FRAGMENT.componentClassName(model.packageName, model.bridgeName),
                ),
            )
        }
    }

    private fun buildInjectMethod(model: FeatureBridgeModel): MethodSpec {
        val method = MethodSpec.methodBuilder("inject")
            .addAnnotation(Override::class.java)
            .addModifiers(Modifier.PUBLIC)
            .addParameter(model.contextClass, "context")
            .addParameter(TypeName.OBJECT, "target")
            .returns(TypeName.BOOLEAN)

        val allInjectors = listOf(
            HiltTier.ACTIVITY,
            HiltTier.FRAGMENT,
            HiltTier.VIEW_WITH_FRAGMENT,
            HiltTier.VIEW,
            HiltTier.SERVICE,
            HiltTier.SINGLETON,
        ).flatMap { tier -> model.injectorsByTier[tier].orEmpty() }
            .sortedWith(
                compareByDescending<FeatureBridgeModel.InjectorSpec> { it.superclassDepth }
                    .thenBy { it.targetClassName.canonicalName() },
            )

        for (injector in allInjectors) {
            method.beginControlFlow("if (target instanceof \$T)", injector.targetClassName)
            when (injector.tier) {
                HiltTier.SINGLETON -> {
                    method.addStatement(
                        "getOrCreateSingleton(context.getApplication(), " +
                            "context.getBaseSingletonComponent()).\$L((\$T) target)",
                        injector.methodName,
                        injector.targetClassName,
                    )
                }

                HiltTier.ACTIVITY -> {
                    method.addStatement(
                        "getOrCreateActivity(context).\$L((\$T) target)",
                        injector.methodName,
                        injector.targetClassName,
                    )
                }

                HiltTier.FRAGMENT -> {
                    method.addStatement(
                        "getOrCreateFragment(context).\$L((\$T) target)",
                        injector.methodName,
                        injector.targetClassName,
                    )
                }

                HiltTier.VIEW -> {
                    method.addStatement(
                        "createViewComponent(context).\$L((\$T) target)",
                        injector.methodName,
                        injector.targetClassName,
                    )
                }

                HiltTier.VIEW_WITH_FRAGMENT -> {
                    method.addStatement(
                        "createViewWithFragmentComponent(context).\$L((\$T) target)",
                        injector.methodName,
                        injector.targetClassName,
                    )
                }

                HiltTier.SERVICE -> {
                    method.addStatement(
                        "createServiceComponent(context).\$L((\$T) target)",
                        injector.methodName,
                        injector.targetClassName,
                    )
                }

                HiltTier.ACTIVITY_RETAINED, HiltTier.VIEW_MODEL -> {
                    error(
                        "Unexpected injector tier ${injector.tier} for ${injector.targetClassName}",
                    )
                }
            }
            method.addStatement("return true")
            method.endControlFlow()
        }

        method.addStatement("return false")
        return method.build()
    }

    private fun addComponentAccessors(builder: TypeSpec.Builder, model: FeatureBridgeModel) {
        builder.addMethod(buildGetOrCreateSingleton(model))
        if (model.needActivityRetained) {
            builder.addMethod(buildGetOrCreateRetained(model))
        }
        if (model.needActivity) {
            builder.addMethod(buildGetOrCreateActivity(model))
        }
        if (model.needFragment) {
            builder.addMethod(buildGetOrCreateFragment(model))
        }
        if (model.needView) {
            builder.addMethod(buildCreateView(model, HiltTier.VIEW))
        }
        if (model.needViewWithFragment) {
            builder.addMethod(buildCreateView(model, HiltTier.VIEW_WITH_FRAGMENT))
        }
        if (model.needService) {
            builder.addMethod(buildCreateService(model))
        }
    }

    private fun buildGetOrCreateSingleton(model: FeatureBridgeModel): MethodSpec {
        val singletonC = HiltTier.SINGLETON.componentClassName(model.packageName, model.bridgeName)
        val daggerSingleton = ClassName.get(
            model.packageName,
            "Dagger${model.bridgeName}SingletonC",
        )
        val method = MethodSpec.methodBuilder("getOrCreateSingleton")
            .addModifiers(Modifier.PRIVATE)
            .addParameter(ANDROID_APPLICATION, "application")
            .addParameter(TypeName.OBJECT, "baseSingletonC")
            .returns(singletonC)

        method.beginControlFlow("return singletonComponents.computeIfAbsent(baseSingletonC, key ->")
        method.addStatement("\$T.Builder builder = \$T.builder()", singletonC, daggerSingleton)
        if (FeatureModuleCodegen.needsApplicationBindsInstance(model)) {
            method.addStatement("builder.application(application)")
        }
        model.baseEntryPointsByTier[HiltTier.SINGLETON].orEmpty().forEachIndexed { idx, ep ->
            method.addStatement(
                "builder.baseBridge\$L(\$T.get(key, \$T.class))",
                idx,
                ENTRY_POINTS,
                ep.className,
            )
        }
        method.addStatement("return builder.build()")
        method.endControlFlow(")")
        return method.build()
    }

    private fun buildGetOrCreateRetained(model: FeatureBridgeModel): MethodSpec {
        val singletonC = HiltTier.SINGLETON.componentClassName(model.packageName, model.bridgeName)
        val retainedC = HiltTier.ACTIVITY_RETAINED.componentClassName(
            model.packageName,
            model.bridgeName,
        )
        val supplierType = ParameterizedTypeName.get(
            ClassName.get(Supplier::class.java),
            TypeName.OBJECT,
        )
        val retainedBridges = model.baseEntryPointsByTier[HiltTier.ACTIVITY_RETAINED].orEmpty()

        val method = MethodSpec.methodBuilder("getOrCreateRetained")
            .addModifiers(Modifier.PRIVATE)
            .addParameter(ANDROID_APPLICATION, "application")
            .addParameter(TypeName.OBJECT, "baseSingletonC")
            .addParameter(ACTIVITY_RETAINED_LIFECYCLE, "lifecycle")
            .addParameter(supplierType, "baseRetainedProvider")
            .returns(retainedC)

        method.addStatement("boolean[] newlyCreated = new boolean[1]")
        method.beginControlFlow(
            "\$T component = retainedComponents.computeIfAbsent(lifecycle, key ->",
            retainedC,
        )
        method.addStatement("newlyCreated[0] = true")
        method.addStatement(
            "\$T singletonC = getOrCreateSingleton(application, baseSingletonC)",
            singletonC,
        )
        method.addStatement(
            "\$T.Builder builder = singletonC.activityRetainedComponentBuilder()",
            retainedC,
        )
        if (FeatureModuleCodegen.needsRetainedLifecycleBindsInstance(model)) {
            method.addStatement("builder.activityRetainedLifecycle(key)")
        }
        if (retainedBridges.isNotEmpty()) {
            method.addStatement("\$T baseRetainedC = baseRetainedProvider.get()", TypeName.OBJECT)
            retainedBridges.forEachIndexed { idx, ep ->
                method.addStatement(
                    "builder.baseBridge\$L(\$T.get(baseRetainedC, \$T.class))",
                    idx,
                    ENTRY_POINTS,
                    ep.className,
                )
            }
        }
        method.addStatement("return builder.build()")
        method.endControlFlow(")")
        method.beginControlFlow("if (newlyCreated[0])")
        method.addStatement(
            "lifecycle.addOnClearedListener(() -> retainedComponents.remove(lifecycle, component))",
        )
        method.endControlFlow()
        method.addStatement("return component")
        return method.build()
    }

    private fun buildGetOrCreateActivity(model: FeatureBridgeModel): MethodSpec {
        val retainedC = HiltTier.ACTIVITY_RETAINED.componentClassName(
            model.packageName,
            model.bridgeName,
        )
        val activityC = HiltTier.ACTIVITY.componentClassName(model.packageName, model.bridgeName)
        val method = MethodSpec.methodBuilder("getOrCreateActivity")
            .addModifiers(Modifier.PRIVATE)
            .addParameter(model.contextClass, "context")
            .returns(activityC)

        method.addStatement(
            "\$T baseActivityC = context.getBaseActivityComponent()",
            TypeName.OBJECT,
        )
        method.addStatement("\$T activity = context.getActivity()", ANDROID_ACTIVITY)
        method.addStatement("boolean[] newlyCreated = new boolean[1]")
        method.beginControlFlow(
            "\$T component = activityComponents.computeIfAbsent(baseActivityC, key ->",
            activityC,
        )
        method.addStatement("newlyCreated[0] = true")
        method.addStatement(
            "\$T retainedC = getOrCreateRetained(context.getApplication(), " +
                "context.getBaseSingletonComponent(), context.getRetainedLifecycle(), " +
                "context::requireBaseActivityRetainedComponent)",
            retainedC,
        )
        method.addStatement(
            "\$T.Builder builder = retainedC.activityComponentBuilder()",
            activityC,
        )
        if (FeatureModuleCodegen.needsActivityBindsInstance(model)) {
            method.addStatement("builder.activity(activity)")
        }
        model.baseEntryPointsByTier[HiltTier.ACTIVITY].orEmpty().forEachIndexed { idx, ep ->
            method.addStatement(
                "builder.baseBridge\$L(\$T.get(key, \$T.class))",
                idx,
                ENTRY_POINTS,
                ep.className,
            )
        }
        method.addStatement("return builder.build()")
        method.endControlFlow(")")
        method.beginControlFlow("if (newlyCreated[0] && activity instanceof \$T)", LIFECYCLE_OWNER)
        method.addStatement(
            "\$T lifecycle = ((\$T) activity).getLifecycle()",
            LIFECYCLE,
            LIFECYCLE_OWNER,
        )
        emitDestroyEviction(method, "activityComponents", "baseActivityC", "component")
        method.endControlFlow()
        method.addStatement("return component")
        return method.build()
    }

    private fun buildGetOrCreateFragment(model: FeatureBridgeModel): MethodSpec {
        val activityC = HiltTier.ACTIVITY.componentClassName(model.packageName, model.bridgeName)
        val fragmentC = HiltTier.FRAGMENT.componentClassName(model.packageName, model.bridgeName)
        val method = MethodSpec.methodBuilder("getOrCreateFragment")
            .addModifiers(Modifier.PRIVATE)
            .addParameter(model.contextClass, "context")
            .returns(fragmentC)

        method.addStatement(
            "\$T baseFragmentC = context.getBaseFragmentComponent()",
            TypeName.OBJECT,
        )
        method.addStatement("\$T fragment = context.getFragment()", FRAGMENT)
        method.addStatement("boolean[] newlyCreated = new boolean[1]")
        method.beginControlFlow(
            "\$T component = fragmentComponents.computeIfAbsent(baseFragmentC, key ->",
            fragmentC,
        )
        method.addStatement("newlyCreated[0] = true")
        method.addStatement("\$T activityC = getOrCreateActivity(context)", activityC)
        method.addStatement(
            "\$T.Builder builder = activityC.fragmentComponentBuilder()",
            fragmentC,
        )
        if (FeatureModuleCodegen.needsFragmentBindsInstance(model)) {
            method.addStatement("builder.fragment(fragment)")
        }
        model.baseEntryPointsByTier[HiltTier.FRAGMENT].orEmpty().forEachIndexed { idx, ep ->
            method.addStatement(
                "builder.baseBridge\$L(\$T.get(key, \$T.class))",
                idx,
                ENTRY_POINTS,
                ep.className,
            )
        }
        method.addStatement("return builder.build()")
        method.endControlFlow(")")
        method.beginControlFlow("if (newlyCreated[0])")
        method.addStatement("\$T lifecycle = fragment.getLifecycle()", LIFECYCLE)
        emitDestroyEviction(method, "fragmentComponents", "baseFragmentC", "component")
        method.endControlFlow()
        method.addStatement("return component")
        return method.build()
    }

    private fun buildCreateView(model: FeatureBridgeModel, tier: HiltTier): MethodSpec {
        val isWithFragment = tier == HiltTier.VIEW_WITH_FRAGMENT
        val compClass = tier.componentClassName(model.packageName, model.bridgeName)
        val parentClass = if (isWithFragment) {
            HiltTier.FRAGMENT.componentClassName(model.packageName, model.bridgeName)
        } else {
            HiltTier.ACTIVITY.componentClassName(model.packageName, model.bridgeName)
        }
        val methodName = if (isWithFragment) {
            "createViewWithFragmentComponent"
        } else {
            "createViewComponent"
        }
        val parentCall = if (isWithFragment) {
            "getOrCreateFragment(context)"
        } else {
            "getOrCreateActivity(context)"
        }
        val baseCompGetter = if (isWithFragment) {
            "getBaseViewWithFragmentComponent"
        } else {
            "getBaseViewComponent"
        }

        val method = MethodSpec.methodBuilder(methodName)
            .addModifiers(Modifier.PRIVATE)
            .addParameter(model.contextClass, "context")
            .returns(compClass)

        method.addStatement("\$T parentC = \$L", parentClass, parentCall)
        method.addStatement(
            "\$T.Builder builder = parentC.\$L()",
            compClass,
            tier.builderMethodName,
        )
        if (FeatureModuleCodegen.needsViewBindsInstance(model, tier)) {
            method.addStatement("\$T view = context.getView()", ANDROID_VIEW)
            method.addStatement("builder.view(view)")
        }
        val bridges = model.baseEntryPointsByTier[tier].orEmpty()
        if (bridges.isNotEmpty()) {
            method.addStatement("\$T baseViewC = context.\$L()", TypeName.OBJECT, baseCompGetter)
            bridges.forEachIndexed { idx, ep ->
                method.addStatement(
                    "builder.baseBridge\$L(\$T.get(baseViewC, \$T.class))",
                    idx,
                    ENTRY_POINTS,
                    ep.className,
                )
            }
        }
        method.addStatement("return builder.build()")
        return method.build()
    }

    private fun buildCreateService(model: FeatureBridgeModel): MethodSpec {
        val singletonC = HiltTier.SINGLETON.componentClassName(model.packageName, model.bridgeName)
        val serviceC = HiltTier.SERVICE.componentClassName(model.packageName, model.bridgeName)
        val method = MethodSpec.methodBuilder("createServiceComponent")
            .addModifiers(Modifier.PRIVATE)
            .addParameter(model.contextClass, "context")
            .returns(serviceC)

        method.addStatement(
            "\$T singletonC = getOrCreateSingleton(context.getApplication(), " +
                "context.getBaseSingletonComponent())",
            singletonC,
        )
        method.addStatement("\$T.Builder builder = singletonC.serviceComponentBuilder()", serviceC)
        if (FeatureModuleCodegen.needsServiceBindsInstance(model)) {
            method.addStatement("\$T service = context.getService()", ANDROID_SERVICE)
            method.addStatement("builder.service(service)")
        }
        val bridges = model.baseEntryPointsByTier[HiltTier.SERVICE].orEmpty()
        if (bridges.isNotEmpty()) {
            method.addStatement(
                "\$T baseServiceC = context.getBaseServiceComponent()",
                TypeName.OBJECT,
            )
            bridges.forEachIndexed { idx, ep ->
                method.addStatement(
                    "builder.baseBridge\$L(\$T.get(baseServiceC, \$T.class))",
                    idx,
                    ENTRY_POINTS,
                    ep.className,
                )
            }
        }
        method.addStatement("return builder.build()")
        return method.build()
    }

    private fun emitDestroyEviction(
        method: MethodSpec.Builder,
        mapField: String,
        keyVar: String,
        componentVar: String,
    ) {
        val observerType = TypeSpec.anonymousClassBuilder("")
            .addSuperinterface(LIFECYCLE_EVENT_OBSERVER)
            .addMethod(
                MethodSpec.methodBuilder("onStateChanged")
                    .addAnnotation(Override::class.java)
                    .addModifiers(Modifier.PUBLIC)
                    .addParameter(LIFECYCLE_OWNER, "source")
                    .addParameter(LIFECYCLE.nestedClass("Event"), "event")
                    .beginControlFlow("if (event == \$T.Event.ON_DESTROY)", LIFECYCLE)
                    .addStatement("\$L.remove(\$L, \$L)", mapField, keyVar, componentVar)
                    .addStatement("source.getLifecycle().removeObserver(this)")
                    .endControlFlow()
                    .build(),
            )
            .build()

        method.beginControlFlow(
            "if (lifecycle.getCurrentState() == \$T.State.DESTROYED)",
            LIFECYCLE,
        )
        method.addStatement("\$L.remove(\$L, \$L)", mapField, keyVar, componentVar)
        method.nextControlFlow("else")
        method.addStatement("lifecycle.addObserver(\$L)", observerType)
        method.endControlFlow()
    }

    private fun cacheMapField(name: String, keyType: TypeName, valueType: TypeName): FieldSpec {
        val mapType = ParameterizedTypeName.get(
            ClassName.get(ConcurrentHashMap::class.java),
            keyType,
            valueType,
        )
        return FieldSpec.builder(mapType, name, Modifier.PRIVATE, Modifier.FINAL)
            .initializer("new \$T<>()", ClassName.get(ConcurrentHashMap::class.java))
            .build()
    }
}

package buildtools.hilt

import com.squareup.javapoet.ClassName
import com.squareup.javapoet.FieldSpec
import com.squareup.javapoet.JavaFile
import com.squareup.javapoet.MethodSpec
import com.squareup.javapoet.ParameterizedTypeName
import com.squareup.javapoet.TypeName
import com.squareup.javapoet.TypeSpec
import com.squareup.javapoet.TypeVariableName
import com.squareup.javapoet.WildcardTypeName
import java.util.concurrent.ConcurrentHashMap
import java.util.function.Supplier
import javax.lang.model.element.Modifier

/**
 * Generates `<Name>HiltContributor` implementing the caller-configured SPI interface with
 * deterministic lifecycle-bound `ConcurrentHashMap` caching, injector dispatch across all active
 * Hilt tiers, and direct delegation to Hilt's standard `HiltViewModelFactory`.
 */
object FeatureContributorCodegen {
    private val ENTRY_POINTS = ClassName.get("dagger.hilt", "EntryPoints")
    private val ACTIVITY_RETAINED_LIFECYCLE =
        ClassName.get("dagger.hilt.android", "ActivityRetainedLifecycle")
    private val HILT_VIEW_MODEL_FACTORY =
        ClassName.get("dagger.hilt.android.internal.lifecycle", "HiltViewModelFactory")
    private val LIFECYCLE = ClassName.get("androidx.lifecycle", "Lifecycle")
    private val LIFECYCLE_OWNER = ClassName.get("androidx.lifecycle", "LifecycleOwner")
    private val LIFECYCLE_EVENT_OBSERVER =
        ClassName.get("androidx.lifecycle", "LifecycleEventObserver")
    private val VIEW_MODEL = ClassName.get("androidx.lifecycle", "ViewModel")
    private val VM_PROVIDER_FACTORY =
        ClassName.get("androidx.lifecycle", "ViewModelProvider", "Factory")
    private val CREATION_EXTRAS = ClassName.get("androidx.lifecycle.viewmodel", "CreationExtras")
    private val ANDROID_APPLICATION = ClassName.get("android.app", "Application")
    private val ANDROID_ACTIVITY = ClassName.get("android.app", "Activity")
    private val ANDROID_SERVICE = ClassName.get("android.app", "Service")
    private val ANDROID_VIEW = ClassName.get("android.view", "View")
    private val FRAGMENT = ClassName.get("androidx.fragment.app", "Fragment")

    private val CLASS_WILDCARD = ParameterizedTypeName.get(
        ClassName.get(Class::class.java),
        WildcardTypeName.subtypeOf(TypeName.OBJECT),
    )

    fun contributorClassName(model: FeatureBridgeModel): ClassName =
        ClassName.get(model.packageName, "${model.bridgeName}HiltContributor")

    fun generate(model: FeatureBridgeModel): JavaFile {
        val className = contributorClassName(model)
        val type = TypeSpec.classBuilder(className)
            .addModifiers(Modifier.PUBLIC, Modifier.FINAL)
            .addSuperinterface(model.contributorInterface)
            .addMethod(MethodSpec.constructorBuilder().addModifiers(Modifier.PUBLIC).build())
            .apply {
                if (model.needViewModel) {
                    addField(
                        FieldSpec.builder(
                            VM_PROVIDER_FACTORY,
                            "UNUSED_VM_DELEGATE",
                            Modifier.PRIVATE,
                            Modifier.STATIC,
                            Modifier.FINAL,
                        ).initializer("new \$T() {}", VM_PROVIDER_FACTORY).build(),
                    )
                }
                addCacheFields(this, model)
                addMethod(buildInjectMethod(model))
                addMethod(buildCreateViewModelMethod(model))
                addComponentAccessors(this, model)
                if (model.needActivity || model.needFragment) {
                    addMethod(buildLifecycleBoundCacheHelper())
                }
            }
            .build()
        return JavaFile.builder(model.packageName, type).build()
    }

    private fun addCacheFields(builder: TypeSpec.Builder, model: FeatureBridgeModel) {
        val tiers = listOf(
            HiltTier.SINGLETON to ("singletonComponents" to TypeName.OBJECT),
            HiltTier.ACTIVITY_RETAINED to ("retainedComponents" to ACTIVITY_RETAINED_LIFECYCLE),
            HiltTier.ACTIVITY to ("activityComponents" to TypeName.OBJECT),
            HiltTier.FRAGMENT to ("fragmentComponents" to TypeName.OBJECT),
        )
        for ((tier, spec) in tiers) {
            if (!model.isTierActive(tier)) continue
            val mapType = ParameterizedTypeName.get(
                ClassName.get(ConcurrentHashMap::class.java),
                spec.second,
                tier.componentClassName(model.packageName, model.bridgeName),
            )
            builder.addField(
                FieldSpec.builder(mapType, spec.first, Modifier.PRIVATE, Modifier.FINAL)
                    .initializer("new \$T<>()", ClassName.get(ConcurrentHashMap::class.java))
                    .build(),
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
        ).flatMap { model.injectorsByTier[it].orEmpty() }.sortedWith(
            compareByDescending<FeatureBridgeModel.InjectorSpec> { it.superclassDepth }
                .thenBy { it.targetClassName.canonicalName() },
        )

        for (injector in allInjectors) {
            val receiverExpr = when (injector.tier) {
                HiltTier.SINGLETON ->
                    "getOrCreateSingleton(context.getApplication(), " +
                        "context.getBaseSingletonComponent())"

                HiltTier.ACTIVITY -> "getOrCreateActivity(context)"

                HiltTier.FRAGMENT -> "getOrCreateFragment(context)"

                HiltTier.VIEW -> "createViewComponent(context)"

                HiltTier.VIEW_WITH_FRAGMENT -> "createViewWithFragmentComponent(context)"

                HiltTier.SERVICE -> "createServiceComponent(context)"

                HiltTier.ACTIVITY_RETAINED, HiltTier.VIEW_MODEL ->
                    error("Unexpected injector tier ${injector.tier}")
            }
            method.beginControlFlow("if (target instanceof \$T)", injector.targetClassName)
                .addStatement(
                    "\$L.\$L((\$T) target)",
                    receiverExpr,
                    injector.methodName,
                    injector.targetClassName,
                )
                .addStatement("return true")
                .endControlFlow()
        }
        return method.addStatement("return false").build()
    }

    private fun buildCreateViewModelMethod(model: FeatureBridgeModel): MethodSpec {
        val modelClassType = ParameterizedTypeName.get(
            ClassName.get(Class::class.java),
            WildcardTypeName.subtypeOf(VIEW_MODEL),
        )
        val method = MethodSpec.methodBuilder("createViewModel")
            .addAnnotation(Override::class.java)
            .addModifiers(Modifier.PUBLIC)
            .addParameter(model.viewModelContextClass, "context")
            .addParameter(modelClassType, "modelClass")
            .addParameter(CREATION_EXTRAS, "extras")
            .returns(VIEW_MODEL)
        if (!model.needViewModel) {
            return method.addStatement("return null").build()
        }
        val retainedC = HiltTier.ACTIVITY_RETAINED.componentClassName(
            model.packageName,
            model.bridgeName,
        )
        val keysMapType = ParameterizedTypeName.get(
            ClassName.get(Map::class.java),
            CLASS_WILDCARD,
            ClassName.get(Boolean::class.javaObjectType),
        )
        return method
            .addStatement(
                "\$T retainedC = getOrCreateRetained(context.getApplication(), " +
                    "context.getBaseSingletonComponent(), context.getRetainedLifecycle(), " +
                    "context::requireBaseActivityRetainedComponent)",
                retainedC,
            )
            .addStatement("\$T keys = retainedC.hiltViewModelKeySet()", keysMapType)
            .beginControlFlow("if (!keys.containsKey(modelClass))")
            .addStatement("return null")
            .endControlFlow()
            .addStatement(
                "return new \$T(keys, UNUSED_VM_DELEGATE, retainedC.viewModelComponentBuilder())" +
                    ".create(modelClass, extras)",
                HILT_VIEW_MODEL_FACTORY,
            )
            .build()
    }

    private fun addComponentAccessors(builder: TypeSpec.Builder, model: FeatureBridgeModel) {
        builder.addMethod(buildGetOrCreateSingleton(model))
        if (model.needActivityRetained) builder.addMethod(buildGetOrCreateRetained(model))
        if (model.needActivity) builder.addMethod(buildGetOrCreateActivity(model))
        if (model.needFragment) builder.addMethod(buildGetOrCreateFragment(model))
        if (model.needView) builder.addMethod(buildTransientTier(model, HiltTier.VIEW))
        if (model.needViewWithFragment) {
            builder.addMethod(buildTransientTier(model, HiltTier.VIEW_WITH_FRAGMENT))
        }
        if (model.needService) builder.addMethod(buildTransientTier(model, HiltTier.SERVICE))
    }

    private fun buildGetOrCreateSingleton(model: FeatureBridgeModel): MethodSpec {
        val comp = HiltTier.SINGLETON.componentClassName(model.packageName, model.bridgeName)
        val dagger = ClassName.get(model.packageName, "Dagger${model.bridgeName}SingletonC")
        return MethodSpec.methodBuilder("getOrCreateSingleton")
            .addModifiers(Modifier.PRIVATE)
            .addParameter(ANDROID_APPLICATION, "application")
            .addParameter(TypeName.OBJECT, "baseSingletonC")
            .returns(comp)
            .beginControlFlow("return singletonComponents.computeIfAbsent(baseSingletonC, key ->")
            .addStatement("\$T.Builder builder = \$T.builder()", comp, dagger)
            .apply {
                if (FeatureModuleCodegen.needsBindsInstance(model, HiltTier.SINGLETON)) {
                    addStatement("builder.application(application)")
                }
                addBaseBridgeCalls(this, model, HiltTier.SINGLETON, "key")
            }
            .addStatement("return builder.build()")
            .endControlFlow(")")
            .build()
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
        val bridges = model.baseEntryPointsByTier[HiltTier.ACTIVITY_RETAINED].orEmpty()
        return MethodSpec.methodBuilder("getOrCreateRetained")
            .addModifiers(Modifier.PRIVATE)
            .addParameter(ANDROID_APPLICATION, "application")
            .addParameter(TypeName.OBJECT, "baseSingletonC")
            .addParameter(ACTIVITY_RETAINED_LIFECYCLE, "lifecycle")
            .addParameter(supplierType, "baseRetainedProvider")
            .returns(retainedC)
            .addStatement("boolean[] created = new boolean[1]")
            .beginControlFlow(
                "\$T component = retainedComponents.computeIfAbsent(lifecycle, key ->",
                retainedC,
            )
            .addStatement("created[0] = true")
            .addStatement(
                "\$T singletonC = getOrCreateSingleton(application, baseSingletonC)",
                singletonC,
            )
            .addStatement(
                "\$T.Builder builder = singletonC.activityRetainedComponentBuilder()",
                retainedC,
            )
            .apply {
                if (FeatureModuleCodegen.needsBindsInstance(model, HiltTier.ACTIVITY_RETAINED)) {
                    addStatement("builder.activityRetainedLifecycle(key)")
                }
                if (bridges.isNotEmpty()) {
                    addStatement("\$T baseRetainedC = baseRetainedProvider.get()", TypeName.OBJECT)
                    addBaseBridgeCalls(this, model, HiltTier.ACTIVITY_RETAINED, "baseRetainedC")
                }
            }
            .addStatement("return builder.build()")
            .endControlFlow(")")
            .beginControlFlow("if (created[0])")
            .addStatement(
                "lifecycle.addOnClearedListener(() -> retainedComponents.remove(lifecycle, " +
                    "component))",
            )
            .endControlFlow()
            .addStatement("return component")
            .build()
    }

    private fun buildGetOrCreateActivity(model: FeatureBridgeModel): MethodSpec {
        val retainedC = HiltTier.ACTIVITY_RETAINED.componentClassName(
            model.packageName,
            model.bridgeName,
        )
        val activityC = HiltTier.ACTIVITY.componentClassName(model.packageName, model.bridgeName)
        return MethodSpec.methodBuilder("getOrCreateActivity")
            .addModifiers(Modifier.PRIVATE)
            .addParameter(model.contextClass, "context")
            .returns(activityC)
            .addStatement(
                "\$T baseActivityC = context.getBaseActivityComponent()",
                TypeName.OBJECT,
            )
            .addStatement("\$T activity = context.getActivity()", ANDROID_ACTIVITY)
            .addStatement(
                "\$T lifecycle = (activity instanceof \$T) ? ((\$T) activity).getLifecycle() : null",
                LIFECYCLE,
                LIFECYCLE_OWNER,
                LIFECYCLE_OWNER,
            )
            .beginControlFlow(
                "return getOrCreateLifecycleBound(activityComponents, baseActivityC, lifecycle, () ->",
            )
            .addStatement(
                "\$T retainedC = getOrCreateRetained(context.getApplication(), " +
                    "context.getBaseSingletonComponent(), context.getRetainedLifecycle(), " +
                    "context::requireBaseActivityRetainedComponent)",
                retainedC,
            )
            .addStatement("\$T.Builder builder = retainedC.activityComponentBuilder()", activityC)
            .apply {
                if (FeatureModuleCodegen.needsBindsInstance(model, HiltTier.ACTIVITY)) {
                    addStatement("builder.activity(activity)")
                }
                addBaseBridgeCalls(this, model, HiltTier.ACTIVITY, "baseActivityC")
            }
            .addStatement("return builder.build()")
            .endControlFlow(")")
            .build()
    }

    private fun buildGetOrCreateFragment(model: FeatureBridgeModel): MethodSpec {
        val activityC = HiltTier.ACTIVITY.componentClassName(model.packageName, model.bridgeName)
        val fragmentC = HiltTier.FRAGMENT.componentClassName(model.packageName, model.bridgeName)
        return MethodSpec.methodBuilder("getOrCreateFragment")
            .addModifiers(Modifier.PRIVATE)
            .addParameter(model.contextClass, "context")
            .returns(fragmentC)
            .addStatement(
                "\$T baseFragmentC = context.getBaseFragmentComponent()",
                TypeName.OBJECT,
            )
            .addStatement("\$T fragment = context.getFragment()", FRAGMENT)
            .beginControlFlow(
                "return getOrCreateLifecycleBound(fragmentComponents, baseFragmentC, " +
                    "fragment.getLifecycle(), () ->",
            )
            .addStatement("\$T activityC = getOrCreateActivity(context)", activityC)
            .addStatement("\$T.Builder builder = activityC.fragmentComponentBuilder()", fragmentC)
            .apply {
                if (FeatureModuleCodegen.needsBindsInstance(model, HiltTier.FRAGMENT)) {
                    addStatement("builder.fragment(fragment)")
                }
                addBaseBridgeCalls(this, model, HiltTier.FRAGMENT, "baseFragmentC")
            }
            .addStatement("return builder.build()")
            .endControlFlow(")")
            .build()
    }

    private fun buildTransientTier(model: FeatureBridgeModel, tier: HiltTier): MethodSpec {
        val comp = tier.componentClassName(model.packageName, model.bridgeName)
        val (methodName, parentTier, parentExpr, bindName, bindType, bindGetter, baseGetter) =
            when (tier) {
                HiltTier.VIEW -> TransientSpec(
                    "createViewComponent",
                    HiltTier.ACTIVITY,
                    "getOrCreateActivity(context)",
                    "view",
                    ANDROID_VIEW,
                    "getView",
                    "getBaseViewComponent",
                )

                HiltTier.VIEW_WITH_FRAGMENT -> TransientSpec(
                    "createViewWithFragmentComponent",
                    HiltTier.FRAGMENT,
                    "getOrCreateFragment(context)",
                    "view",
                    ANDROID_VIEW,
                    "getView",
                    "getBaseViewWithFragmentComponent",
                )

                HiltTier.SERVICE -> TransientSpec(
                    "createServiceComponent",
                    HiltTier.SINGLETON,
                    "getOrCreateSingleton(context.getApplication(), " +
                        "context.getBaseSingletonComponent())",
                    "service",
                    ANDROID_SERVICE,
                    "getService",
                    "getBaseServiceComponent",
                )

                HiltTier.SINGLETON,
                HiltTier.ACTIVITY_RETAINED,
                HiltTier.ACTIVITY,
                HiltTier.VIEW_MODEL,
                HiltTier.FRAGMENT,
                -> error("Unsupported transient tier: $tier")
            }
        val parentClass = parentTier.componentClassName(model.packageName, model.bridgeName)
        return MethodSpec.methodBuilder(methodName)
            .addModifiers(Modifier.PRIVATE)
            .addParameter(model.contextClass, "context")
            .returns(comp)
            .addStatement("\$T parentC = \$L", parentClass, parentExpr)
            .addStatement("\$T.Builder builder = parentC.\$L()", comp, tier.builderMethodName)
            .apply {
                if (FeatureModuleCodegen.needsBindsInstance(model, tier)) {
                    addStatement("\$T instance = context.\$L()", bindType, bindGetter)
                    addStatement("builder.\$L(instance)", bindName)
                }
                if (model.baseEntryPointsByTier[tier].orEmpty().isNotEmpty()) {
                    addStatement("\$T baseComp = context.\$L()", TypeName.OBJECT, baseGetter)
                    addBaseBridgeCalls(this, model, tier, "baseComp")
                }
            }
            .addStatement("return builder.build()")
            .build()
    }

    private fun buildLifecycleBoundCacheHelper(): MethodSpec {
        val typeVar = TypeVariableName.get("T")
        val mapType = ParameterizedTypeName.get(
            ClassName.get(ConcurrentHashMap::class.java),
            TypeName.OBJECT,
            typeVar,
        )
        val supplierType = ParameterizedTypeName.get(ClassName.get(Supplier::class.java), typeVar)
        return MethodSpec.methodBuilder("getOrCreateLifecycleBound")
            .addModifiers(Modifier.PRIVATE, Modifier.STATIC)
            .addTypeVariable(typeVar)
            .addParameter(mapType, "cache")
            .addParameter(TypeName.OBJECT, "key")
            .addParameter(LIFECYCLE, "lifecycle")
            .addParameter(supplierType, "factory")
            .returns(typeVar)
            .addCode(
                """
                boolean[] created = new boolean[1];
                ${'$'}T component = cache.computeIfAbsent(key, ignored -> {
                  created[0] = true;
                  return factory.get();
                });
                if (created[0] && lifecycle != null) {
                  if (lifecycle.getCurrentState() == ${'$'}T.State.DESTROYED) {
                    cache.remove(key, component);
                  } else {
                    lifecycle.addObserver(new ${'$'}T() {
                      @Override
                      public void onStateChanged(${'$'}T source, ${'$'}T.Event event) {
                        if (event == ${'$'}T.Event.ON_DESTROY) {
                          cache.remove(key, component);
                          source.getLifecycle().removeObserver(this);
                        }
                      }
                    });
                  }
                }
                return component;
                """.trimIndent() + "\n",
                typeVar,
                LIFECYCLE,
                LIFECYCLE_EVENT_OBSERVER,
                LIFECYCLE_OWNER,
                LIFECYCLE,
                LIFECYCLE,
            )
            .build()
    }

    private fun addBaseBridgeCalls(
        method: MethodSpec.Builder,
        model: FeatureBridgeModel,
        tier: HiltTier,
        baseCompExpr: String,
    ) {
        model.baseEntryPointsByTier[tier].orEmpty().forEachIndexed { idx, ep ->
            method.addStatement(
                "builder.baseBridge\$L(\$T.get(\$L, \$T.class))",
                idx,
                ENTRY_POINTS,
                baseCompExpr,
                ep.className,
            )
        }
    }

    private data class TransientSpec(
        val methodName: String,
        val parentTier: HiltTier,
        val parentExpr: String,
        val bindName: String,
        val bindType: ClassName,
        val bindGetter: String,
        val baseGetter: String,
    )
}

package com.github.rosetta.arch

import android.content.Context

class ExtensionFactoryRegistry internal constructor(providers: List<ExtensionFactory<*>>) {
    private constructor(context: Context) : this(
        ApkServiceLoader.load(context, ExtensionFactory::class.java),
    )

    private val factories: Map<ExtensionKey, ExtensionFactory<*>> = buildMap {
        providers.forEach { factory ->
            check(put(factory.key, factory) == null) {
                "Duplicate ExtensionFactory: ${factory.key.value}"
            }
        }
    }
    private val byType: Map<Class<*>, ExtensionFactory<*>> =
        factories.values.associateBy { it.javaClass }

    fun find(key: ExtensionKey): ExtensionFactory<*>? = factories[key]

    fun get(key: ExtensionKey): ExtensionFactory<*> =
        requireNotNull(factories[key]) { "Unknown extension: ${key.value}" }

    fun <Factory : ExtensionFactory<*>> get(type: Class<Factory>): Factory = requireNotNull(
        type.cast(
            requireNotNull(byType[type]) {
                "Unregistered extension factory: ${type.name}"
            },
        ),
    )

    fun keys(): Set<ExtensionKey> = factories.keys

    companion object {
        private var instance: ExtensionFactoryRegistry? = null

        @Synchronized
        fun getInstance(context: Context): ExtensionFactoryRegistry =
            instance ?: ExtensionFactoryRegistry(context).also { instance = it }
    }
}

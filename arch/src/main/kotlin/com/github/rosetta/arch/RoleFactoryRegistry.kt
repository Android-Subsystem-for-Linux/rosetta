package com.github.rosetta.arch

import android.content.Context
import com.github.rosetta.arch.parcel.RoleKey

class RoleFactoryRegistry private constructor(context: Context) {
    private val factories: Map<RoleKey, RoleFactory<*, *>> = buildMap {
        ApkServiceLoader.load(context, RoleFactory::class.java).forEach { factory ->
            check(put(factory.key, factory) == null) {
                "Duplicate RoleFactory: ${factory.key.value}"
            }
        }
    }
    private val byType: Map<Class<*>, RoleFactory<*, *>> =
        factories.values.associateBy { it.javaClass }

    fun find(key: RoleKey): RoleFactory<*, *>? = factories[key]

    fun get(key: RoleKey): RoleFactory<*, *> =
        requireNotNull(factories[key]) { "Unknown role: ${key.value}" }

    fun <Factory : RoleFactory<*, *>> get(type: Class<Factory>): Factory = requireNotNull(
        type.cast(
            requireNotNull(byType[type]) {
                "Unregistered factory: ${type.name}"
            },
        ),
    )

    fun keys(): Set<RoleKey> = factories.keys

    companion object {
        private var instance: RoleFactoryRegistry? = null

        @Synchronized
        fun getInstance(context: Context): RoleFactoryRegistry =
            instance ?: RoleFactoryRegistry(context).also { instance = it }
    }
}

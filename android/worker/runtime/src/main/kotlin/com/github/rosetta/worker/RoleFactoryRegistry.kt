package com.github.rosetta.worker

import android.content.Context
import com.github.rosetta.worker.parcel.RoleKey

class RoleFactoryRegistry(factories: Iterable<RoleFactory<*, *>>) {
    private val factories: Map<RoleKey, RoleFactory<*, *>> = buildMap {
        factories.forEach { factory ->
            check(put(factory.key, factory) == null) {
                "Duplicate RoleFactory: ${factory.key.value}"
            }
        }
    }
    private val byType: Map<Class<*>, RoleFactory<*, *>> =
        this.factories.values.associateBy { it.javaClass }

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
        fun discover(context: Context): RoleFactoryRegistry =
            RoleFactoryRegistry(ApkServiceLoader.load(context, RoleFactory::class.java))
    }
}

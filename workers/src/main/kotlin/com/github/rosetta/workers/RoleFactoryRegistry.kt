package com.github.rosetta.workers

import com.github.rosetta.workers.parcel.RoleKey
import java.util.ServiceLoader

object RoleFactoryRegistry {
    private val factories: Map<RoleKey, RoleFactory<*, *>> = buildMap {
        ServiceLoader.load(RoleFactory::class.java, RoleFactory::class.java.classLoader)
            .forEach { factory ->
                check(put(factory.key, factory) == null) {
                    "Duplicate RoleFactory: ${factory.key.value}"
                }
            }
    }
    private val byType: Map<Class<*>, RoleFactory<*, *>> =
        factories.values.associateBy { it.javaClass }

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
}

package com.github.rosetta.arch

/** SPI provider for an in-process Worker [Extension], discovered via [ApkServiceLoader]. */
interface ExtensionFactory<Arguments : Any> {
    val key: ExtensionKey
    val argumentsType: Class<Arguments>

    fun create(arguments: Arguments, environment: ExtensionEnvironment): Extension<Arguments>

    /** The checked bridge keeps type erasure confined to the creation boundary. */
    fun instantiate(arguments: Any, environment: ExtensionEnvironment): Extension<*> =
        create(requireNotNull(argumentsType.cast(arguments)), environment)
}

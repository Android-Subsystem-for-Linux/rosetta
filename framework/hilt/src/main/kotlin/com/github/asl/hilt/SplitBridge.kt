package com.github.asl.hilt

/**
 * Marks a base-owned `@EntryPoint` interface as part of the public Split APK bridge contract so
 * `hilt_feature_bridge` discovers it automatically from base compile jars without maintaining
 * FQCN string lists in BUILD files.
 */
@Target(AnnotationTarget.CLASS)
@Retention(AnnotationRetention.BINARY)
annotation class SplitBridge

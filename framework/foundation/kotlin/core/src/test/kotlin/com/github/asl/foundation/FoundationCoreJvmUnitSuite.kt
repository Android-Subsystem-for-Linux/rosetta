package com.github.asl.foundation

import com.github.asl.foundation.io.HexIdsTest
import com.github.asl.foundation.os.AndroidCaCertStoreTest
import com.github.asl.foundation.os.DeviceSocInfoTest
import com.github.asl.foundation.os.KeyStoreEnvelopeTest
import com.github.asl.foundation.os.RuntimePermissionRegistryTest
import com.github.asl.foundation.os.SystemCleanerTest
import com.github.asl.foundation.split.ApkServiceLoaderTest
import com.github.asl.foundation.split.SplitComponentFactoryTest
import com.github.asl.foundation.split.SplitServiceCacheTest
import org.junit.runner.RunWith
import org.junit.runners.Suite

/** Groups pure JVM unit tests for `//framework/foundation/kotlin/core`. */
@RunWith(Suite::class)
@Suite.SuiteClasses(
    ApkServiceLoaderTest::class,
    KeyStoreEnvelopeTest::class,
    AndroidCaCertStoreTest::class,
    RuntimePermissionRegistryTest::class,
    SplitComponentFactoryTest::class,
    SplitServiceCacheTest::class,
    SystemCleanerTest::class,
    DeviceSocInfoTest::class,
    HexIdsTest::class,
)
class FoundationCoreJvmUnitSuite

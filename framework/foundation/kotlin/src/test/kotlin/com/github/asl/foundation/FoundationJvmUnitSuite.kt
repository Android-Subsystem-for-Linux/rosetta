package com.github.asl.foundation

import com.github.asl.foundation.io.AssetSlicesTest
import com.github.asl.foundation.io.HexIdsTest
import com.github.asl.foundation.io.ZstdBundlesTest
import com.github.asl.foundation.net.AndroidNetworkTrackerTest
import com.github.asl.foundation.os.AndroidCaCertStoreTest
import com.github.asl.foundation.os.DeviceSocInfoTest
import com.github.asl.foundation.os.KeyStoreEnvelopeTest
import com.github.asl.foundation.os.RuntimePermissionRegistryTest
import com.github.asl.foundation.os.SystemCleanerTest
import com.github.asl.foundation.split.ApkServiceLoaderTest
import com.github.asl.foundation.split.SplitComponentFactoryTest
import org.junit.runner.RunWith
import org.junit.runners.Suite

/** Groups pure JVM unit tests that share the standard classpath without native data flags. */
@RunWith(Suite::class)
@Suite.SuiteClasses(
    AndroidNetworkTrackerTest::class,
    ApkServiceLoaderTest::class,
    KeyStoreEnvelopeTest::class,
    AndroidCaCertStoreTest::class,
    RuntimePermissionRegistryTest::class,
    SplitComponentFactoryTest::class,
    SystemCleanerTest::class,
    DeviceSocInfoTest::class,
    HexIdsTest::class,
    ZstdBundlesTest::class,
    AssetSlicesTest::class,
)
class FoundationJvmUnitSuite

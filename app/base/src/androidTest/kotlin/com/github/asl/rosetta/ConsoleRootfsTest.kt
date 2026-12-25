package com.github.asl.rosetta

import android.app.Application
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Prepares the example rootfs and runs busybox applets directly via Supervisor/SentryControl. */
class ConsoleRootfsTest {
    @Test
    fun exampleRootfsRunsAppletsThroughSentry() = runBlocking(Dispatchers.IO) {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val app = instrumentation.targetContext.applicationContext as Application
        val root = RootfsManager.prepareExample(app, instrumentation.context.assets)
        val outputDir = TestFixtures.tempDir(app.cacheDir, "console-test")
        try {
            UpstreamGuest.withSupervisor(app) { guest ->
                val outputs = StringBuilder()
                val commands = listOf(
                    listOf("/bin/busybox", "uname", "-m"),
                    listOf("/bin/busybox", "sh", "-c", "echo nested && id"),
                )
                commands.forEachIndexed { index, argv ->
                    val spec = TestFixtures.ociSpec(
                        root = root,
                        args = argv,
                        env = listOf("PATH=/usr/sbin:/usr/bin:/sbin:/bin"),
                        mounts = listOf(
                            OciSpec.Mount("/proc", "proc", "proc"),
                            OciSpec.Mount("/dev", "devtmpfs", "devtmpfs"),
                            OciSpec.Mount("/dev/pts", "devpts", "devpts"),
                            OciSpec.Mount("/tmp", "tmpfs", "tmpfs"),
                        ),
                        user = OciSpec.User(0, 0),
                        linux = OciSpec.Linux(
                            listOf("pid", "mount", "uts", "ipc", "network")
                                .map(OciSpec::Namespace),
                        ),
                    )
                    val result = guest.run(
                        spec,
                        File(outputDir, "cmd-$index"),
                        System.nanoTime() + 60.seconds.inWholeNanoseconds,
                    )
                    assertNull(result.error)
                    assertEquals(result.text, 0, result.rc)
                    outputs.append(result.text)
                }
                assertTrue(outputs.contains("aarch64"))
                assertTrue(outputs.contains("nested"))
            }
        } finally {
            outputDir.deleteRecursively()
        }
    }
}

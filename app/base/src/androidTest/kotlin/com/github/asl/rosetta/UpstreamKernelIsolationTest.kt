package com.github.asl.rosetta

import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.Json
import org.junit.Assert.assertTrue
import org.junit.Test

/** Every one_sandbox=False body gets a fresh Kernel under its shard's deadline. */
class UpstreamKernelIsolationTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext

    @Test fun isolatedTargets() = runBlocking(Dispatchers.IO) {
        val arguments = InstrumentationRegistry.getArguments()
        val targets = requireNotNull(arguments.getString("isolatedTargets")).split(',')
        val jobs = requireNotNull(arguments.getString("jobs")).toInt()
        require(targets.isNotEmpty() && jobs in 1..2)
        UpstreamGuest.withSupervisor(context) { guest ->
            val failures = targets.filter { target ->
                !UpstreamTarget(context, guest, target, jobs).run { spec, _, output, deadline ->
                    guest.run(Json.encodeToString(spec), output, deadline).report(output.name)
                }
            }
            assertTrue("Failed isolated targets: $failures", failures.isEmpty())
        }
    }
}

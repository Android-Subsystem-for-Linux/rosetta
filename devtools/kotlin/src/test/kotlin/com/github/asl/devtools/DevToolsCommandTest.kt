package com.github.asl.devtools

import com.github.asl.parcel.hosted.SentryState
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.NamedEmployee
import com.github.asl.parcel.process.SpawnedEmployee
import com.github.asl.process.Supervisor
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class DevToolsCommandTest {
    private class FakeSupervisor(private val employees: List<EmployeeInfo> = emptyList()) :
        Supervisor {
        override suspend fun spawn(request: EmployeeRequest): SpawnedEmployee =
            error("unexpected spawn: $request")

        override suspend fun find(name: String): NamedEmployee? = null

        override suspend fun listEmployees(): List<EmployeeInfo> = employees

        override suspend fun stopEmployee(id: EmployeeId) = error("unexpected stopEmployee: $id")
    }

    private fun drainFrames(session: DevToolsSession): List<UpFrame> = buildList {
        while (true) {
            add(session.output.tryReceive().getOrNull() ?: break)
        }
    }

    @Test
    fun missingCommandEmitsErrorAndReturnsOne() = runBlocking {
        val session = DevToolsSession(SupervisorConnector(this), port = 0, token = "t")
        val cmd = DevToolsCommand(FakeSupervisor(), session)

        val code = cmd.execute(Start.getDefaultInstance())
        val frames = drainFrames(session)
        assertEquals(1, code)
        assertEquals(1, frames.size)
        assertEquals(UpFrame.KindCase.ERROR, frames[0].kindCase)
        assertTrue(frames[0].error.message.contains("缺少命令"))
    }

    @Test
    fun featuresAndListPlatformsEmitExpectedOutput() = runBlocking {
        val session = DevToolsSession(SupervisorConnector(this), port = 0, token = "t")
        val cmd = DevToolsCommand(FakeSupervisor(), session)

        val featuresCode = cmd.execute(
            Start.newBuilder().setFeatures(com.google.protobuf.Empty.getDefaultInstance()).build(),
        )
        assertEquals(0, featuresCode)
        val featuresText = drainFrames(session).single().stdout.toStringUtf8()
        val parsed = Json.parseToJsonElement(featuresText).jsonObject
        assertEquals("1.0.0", parsed["ociVersionMin"]!!.jsonPrimitive.content)
        assertEquals("1.0.2", parsed["ociVersionMax"]!!.jsonPrimitive.content)
        assertEquals(
            listOf("ro", "rw"),
            parsed["mountOptions"]!!.jsonArray.map { it.jsonPrimitive.content },
        )

        val platCode = cmd.execute(
            Start.newBuilder()
                .setListPlatforms(com.google.protobuf.Empty.getDefaultInstance())
                .build(),
        )
        assertEquals(0, platCode)
        assertEquals("asl\n", drainFrames(session).single().stdout.toStringUtf8())
    }

    @Test
    fun deleteMissingContainerAndInvalidEventsIntervalFailCleanly() = runBlocking {
        val session = DevToolsSession(SupervisorConnector(this), port = 0, token = "t")
        val cmd = DevToolsCommand(FakeSupervisor(), session)

        val delCode = cmd.execute(
            Start.newBuilder()
                .setDelete(ContainerRef.newBuilder().setContainerId("missing-c"))
                .build(),
        )
        assertEquals(1, delCode)
        assertTrue(drainFrames(session).single().error.message.contains("missing-c"))

        val evCode = cmd.execute(
            Start.newBuilder()
                .setEvents(
                    Events.newBuilder().setContainerId("c1").setIntervalSeconds(0),
                )
                .build(),
        )
        assertEquals(1, evCode)
        assertTrue(drainFrames(session).single().error.message.contains("非法采集间隔"))

        val dispCode = cmd.execute(
            Start.newBuilder().setDisplay(Display.getDefaultInstance()).build(),
        )
        assertEquals(1, dispCode)
        assertTrue(drainFrames(session).single().error.message.contains("缺少操作类型"))
    }

    @Test
    fun listContainersHandlesEmptyAndInvalidFormat() = runBlocking {
        val session = DevToolsSession(SupervisorConnector(this), port = 0, token = "t")
        val cmd = DevToolsCommand(FakeSupervisor(), session)

        val jsonCode = cmd.execute(
            Start.newBuilder()
                .setListContainers(
                    ListContainers.newBuilder().setFormat(ListContainers.Format.JSON),
                )
                .build(),
        )
        assertEquals(0, jsonCode)
        assertEquals("[]\n", drainFrames(session).single().stdout.toStringUtf8())

        val textCode = cmd.execute(
            Start.newBuilder()
                .setListContainers(
                    ListContainers.newBuilder().setFormat(ListContainers.Format.TEXT),
                )
                .build(),
        )
        assertEquals(0, textCode)
        assertTrue(drainFrames(session).isEmpty())

        val badCode = cmd.execute(
            Start.newBuilder()
                .setListContainers(ListContainers.newBuilder().setFormatValue(99))
                .build(),
        )
        assertEquals(1, badCode)
        assertTrue(drainFrames(session).single().error.message.contains("99"))
    }

    @Test(expected = IllegalStateException::class)
    fun statusNameMapsKnownStatesAndRejectsUnknown() {
        assertEquals("creating", DevToolsCommand.statusName(SentryState.STATE_CREATING))
        assertEquals("created", DevToolsCommand.statusName(SentryState.STATE_CREATED))
        assertEquals("running", DevToolsCommand.statusName(SentryState.STATE_RUNNING))
        assertEquals("paused", DevToolsCommand.statusName(SentryState.STATE_PAUSED))
        assertEquals("stopped", DevToolsCommand.statusName(SentryState.STATE_STOPPED))
        DevToolsCommand.statusName(999)
    }
}

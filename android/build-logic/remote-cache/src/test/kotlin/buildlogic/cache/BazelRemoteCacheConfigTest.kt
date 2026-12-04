package buildlogic.cache

import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BazelRemoteCacheConfigTest {
    @Test
    fun expandsConfigAcrossWorkspaceAndUserBazelrc() {
        val dir = Files.createTempDirectory("bazelrc-test-").toFile()
        try {
            val wsRc = dir.resolve(".bazelrc").apply {
                writeText(
                    """
                    # Repo defaults: RBE opt-in only
                    build:rbe --remote_cache=grpcs://remote.buildbuddy.io
                    build:rbe --remote_instance_name=default-inst
                    try-import %workspace%/.bazelrc.user
                    """.trimIndent(),
                )
            }
            val homeRc = dir.resolve("home.bazelrc").apply {
                writeText("common --remote_upload_local_results=false\n")
            }
            val userRc = dir.resolve(".bazelrc.user").apply {
                writeText(
                    """
                    build --config=rbe
                    build:rbe --remote_header=x-buildbuddy-api-key=secret-token-123
                    build --remote_upload_local_results=true
                    """.trimIndent(),
                )
            }

            val parsed = BazelRemoteCacheConfig.parseFiles(listOf(wsRc, homeRc, userRc))
            assertEquals("grpcs://remote.buildbuddy.io", parsed.endpoint)
            assertEquals("default-inst", parsed.instanceName)
            assertEquals(true, parsed.upload)
            assertEquals(mapOf("x-buildbuddy-api-key" to "secret-token-123"), parsed.headers)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun staysDisabledWhenConfigIsNotActivated() {
        val dir = Files.createTempDirectory("bazelrc-local-").toFile()
        try {
            val wsRc = dir.resolve(".bazelrc").apply {
                writeText("build:rbe --remote_cache=grpcs://remote.buildbuddy.io\n")
            }
            val userRc = dir.resolve(".bazelrc.user").apply {
                writeText("build:rbe --remote_header=x-buildbuddy-api-key=secret-token-123\n")
            }

            val parsed = BazelRemoteCacheConfig.parseFiles(listOf(wsRc, userRc))
            assertNull(parsed.endpoint)
            assertTrue(parsed.headers.isEmpty())
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun handlesNoRemoteCacheAndQuotedValues() {
        val dir = Files.createTempDirectory("bazelrc-disable-").toFile()
        try {
            val wsRc = dir.resolve(".bazelrc").apply {
                writeText(
                    """
                    build --remote_cache="http://127.0.0.1:9090"
                    build --noremote_cache
                    """.trimIndent(),
                )
            }
            val parsed = BazelRemoteCacheConfig.parseFiles(listOf(wsRc))
            assertNull(parsed.endpoint)
        } finally {
            dir.deleteRecursively()
        }
    }
}

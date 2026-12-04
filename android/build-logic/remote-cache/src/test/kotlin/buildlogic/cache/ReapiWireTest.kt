package buildlogic.cache

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test

class ReapiWireTest {
    @Test
    fun roundTripsActionResultAndDigest() {
        val payload = "hello-gradle-cache".toByteArray(Charsets.UTF_8)
        val blobDigest = ReapiWire.Digest(ReapiWire.sha256Hex(payload), payload.size.toLong())
        val encoded = ReapiWire.encodeActionResult(ReapiWire.ENTRY_OUTPUT_PATH, blobDigest)
        val decoded = ReapiWire.decodeActionResult(encoded)

        assertEquals(1, decoded.outputFiles.size)
        assertEquals(ReapiWire.ENTRY_OUTPUT_PATH, decoded.outputFiles[0].path)
        assertEquals(blobDigest, decoded.outputFiles[0].digest)
    }

    @Test
    fun actionIdentityMatchesOwnSha256AndSize() {
        val id1 = ReapiWire.actionIdentity("abc123")
        val id2 = ReapiWire.actionIdentity("abc123")

        assertEquals(id1.digest, id2.digest)
        assertEquals(ReapiWire.sha256Hex(id1.actionBytes), id1.digest.hash)
        assertEquals(id1.actionBytes.size.toLong(), id1.digest.sizeBytes)
        assertEquals(64, id1.digest.hash.length)
    }

    @Test
    fun roundTripsByteStreamMessages() {
        val chunk = byteArrayOf(1, 2, 3, 4, 5)
        val writeReq = ReapiWire.encodeWriteRequest(
            "uploads/u/blobs/h/5",
            0L,
            true,
            chunk,
            0,
            chunk.size,
        )
        assertArrayEquals(chunk, ReapiWire.decodeReadResponse(writeReq))
    }

    @Test
    fun decodesFindMissingBlobsFieldTwo() {
        val d1 = ReapiWire.Digest("a".repeat(64), 42L)
        val d2 = ReapiWire.Digest("b".repeat(64), 0L)
        // FindMissingBlobsRequest.blob_digests and FindMissingBlobsResponse.missing_blob_digests
        // both use field number 2 (`repeated Digest = 2`).
        val wire = ReapiWire.encodeFindMissingBlobsRequest("", listOf(d1, d2))
        assertEquals(listOf(d1, d2), ReapiWire.decodeFindMissingBlobsResponse(wire))
    }
}

package org.mediavault.consumer

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Base64

class StreamBridgeLogicTest {

    @Test
    fun parseDeepLinkUriSupportsTitleAndImportLinks() {
        val openTitle = StreamBridgeHelper.parseDeepLinkUri(
            scheme = "streambridge",
            host = "title",
            pathSegments = listOf("tt9876543"),
            dParam = null,
            codeParam = null,
            idParam = null,
        )
        assertEquals(SbDeepLink.OpenTitle("tt9876543"), openTitle)

        val importDoc = StreamBridgeHelper.parseDeepLinkUri(
            scheme = "streambridge",
            host = "import",
            pathSegments = emptyList(),
            dParam = "abc123payload",
            codeParam = null,
            idParam = null,
        )
        assertEquals(SbDeepLink.ImportPublisher("abc123payload"), importDoc)

        assertNull(
            StreamBridgeHelper.parseDeepLinkUri(
                scheme = "https",
                host = "title",
                pathSegments = listOf("tt1"),
                dParam = null,
                codeParam = null,
                idParam = null,
            )
        )
    }

    @Test
    fun classifyHttpStatusMapsPlayerRecoveryActions() {
        assertEquals(PlayerRecoveryAction.REMINT_SAME_RELEASE, StreamBridgeHelper.classifyHttpStatus(404))
        assertEquals(PlayerRecoveryAction.RECONNECTING_RETRY, StreamBridgeHelper.classifyHttpStatus(502))
        assertEquals(PlayerRecoveryAction.RECONNECTING_RETRY, StreamBridgeHelper.classifyHttpStatus(503))
        assertEquals(PlayerRecoveryAction.RANGE_INTERNAL_ERROR, StreamBridgeHelper.classifyHttpStatus(416))
        assertEquals(PlayerRecoveryAction.COPY_UNAVAILABLE, StreamBridgeHelper.classifyHttpStatus(410))
        assertEquals(PlayerRecoveryAction.FATAL_ERROR, StreamBridgeHelper.classifyHttpStatus(500))
    }

    @Test
    fun inspectImportPayloadDetectsRestrictedCatalogMode() {
        val rawRestricted = """{"publisher_id":"pub_1","display_name":"Private Club","mode":"restricted"}"""
        val preview = StreamBridgeHelper.inspectImportPayload(rawRestricted)
        assertTrue(preview.looksRestricted)
        assertEquals("Private Club", preview.displayNameHint)

        val b64Public = Base64.getEncoder().encodeToString(
            """{"envelope":{"publisher_id":"pub_2","display_name":"Public Catalog","mode":"public"}}""".toByteArray()
        )
        val previewPublic = StreamBridgeHelper.inspectImportPayload(b64Public)
        assertFalse(previewPublic.looksRestricted)
        assertEquals("pub_2", previewPublic.publisherIdHint)
    }

    @Test
    fun parseFloodWaitSecondsExtractsSeconds() {
        assertEquals(45L, StreamBridgeHelper.parseFloodWaitSeconds("Telegram FLOOD_WAIT_45 occurred"))
        assertNull(StreamBridgeHelper.parseFloodWaitSeconds("Generic network timeout"))
    }

    @Test
    fun normalizePhoneNumberPreservesPlusAndStripsFormatting() {
        assertEquals("+14155550100", StreamBridgeHelper.normalizePhoneNumber(" +1 (415) 555-0100 "))
        assertEquals("447911123456", StreamBridgeHelper.normalizePhoneNumber("44 7911 123456"))
        assertEquals("", StreamBridgeHelper.normalizePhoneNumber("-"))
    }
}

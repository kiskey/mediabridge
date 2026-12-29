package org.mediavault.shared

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayInputStream

class SharedCoreLogicTest {

    @Test
    fun redactAndRestoreSecretsAcrossSections() {
        val raw = """
            [telegram]
            api_id = 12345
            api_hash = "supersecret_hash_123"

            [ai]
            api_key = "ai_secret_999"

            [network]
            lan = true
            lan_token = "lan_tok_abc"
        """.trimIndent()

        val redacted = ConfigSecretCodec.redactTomlForDisplay(raw)
        assertFalse(redacted.contains("supersecret_hash_123"))
        assertFalse(redacted.contains("ai_secret_999"))
        assertFalse(redacted.contains("lan_tok_abc"))
        assertTrue(ConfigSecretCodec.containsSecretLiteral(raw))
        assertFalse(ConfigSecretCodec.containsSecretLiteral(redacted))

        // Leaving redacted placeholder untouched restores original secret on save
        val edited = redacted.replace("api_id = 12345", "api_id = 67890")
        val restored = ConfigSecretCodec.restoreRedactedSecrets(edited, raw)
        assertTrue(restored.contains("api_id = 67890"))
        assertEquals("supersecret_hash_123", ConfigSecretCodec.readTomlString(restored, "api_hash", section = "telegram"))
        assertEquals("ai_secret_999", ConfigSecretCodec.readTomlString(restored, "api_key", section = "ai"))
        assertEquals("lan_tok_abc", ConfigSecretCodec.readTomlString(restored, "lan_token", section = "network"))

        // Explicitly changing one secret preserves the new value while restoring others
        val replaced = edited.replace(
            """lan_token = "${ConfigSecretCodec.REDACTED_PLACEHOLDER}"""",
            """lan_token = "brand_new_token"""",
        )
        val restoredChanged = ConfigSecretCodec.restoreRedactedSecrets(replaced, raw)
        assertEquals("brand_new_token", ConfigSecretCodec.readTomlString(restoredChanged, "lan_token", section = "network"))
        assertEquals("supersecret_hash_123", ConfigSecretCodec.readTomlString(restoredChanged, "api_hash", section = "telegram"))
    }

    @Test
    fun sectionAwareTomlDoesNotCollideSameKeyAcrossSections() {
        val sample = """
            [directory]
            enabled = false
            channel = "@dir"

            [nostr]
            enabled = true
        """.trimIndent()

        val updated = ConfigSecretCodec.upsertTomlScalar(sample, "enabled", "true", section = "directory")
        assertEquals("true", ConfigSecretCodec.readTomlScalar(updated, "enabled", section = "directory"))
        assertEquals("true", ConfigSecretCodec.readTomlScalar(updated, "enabled", section = "nostr"))

        val updatedNostr = ConfigSecretCodec.upsertTomlScalar(updated, "enabled", "false", section = "nostr")
        assertEquals("true", ConfigSecretCodec.readTomlScalar(updatedNostr, "enabled", section = "directory"))
        assertEquals("false", ConfigSecretCodec.readTomlScalar(updatedNostr, "enabled", section = "nostr"))
    }

    @Test
    fun validateStreamBridgeAndMediaVaultSettings() {
        assertNull(
            ConfigSecretCodec.validateStreamBridgeSettings(
                partBytes = 524288,
                workers = 4,
                port = 9750,
                lanEnabled = true,
                lanToken = "tok123",
                targetBufferBytes = 16_777_216L,
                discoveryOrder = "directory-first",
                acceptPublishers = "any",
                reconnectOverlapSec = 30,
            )
        )
        // 1 MiB forbidden in StreamBridge
        assertNotNull(
            ConfigSecretCodec.validateStreamBridgeSettings(
                partBytes = 1_048_576,
                workers = 4,
                port = 9750,
                lanEnabled = false,
                lanToken = "",
                targetBufferBytes = 16_777_216L,
                discoveryOrder = "directory-first",
                acceptPublishers = "any",
                reconnectOverlapSec = 30,
            )
        )
        // LAN without token forbidden
        assertNotNull(
            ConfigSecretCodec.validateStreamBridgeSettings(
                partBytes = 262144,
                workers = 4,
                port = 9750,
                lanEnabled = true,
                lanToken = "   ",
                targetBufferBytes = 16_777_216L,
                discoveryOrder = "nostr-first",
                acceptPublishers = "allowlist",
                reconnectOverlapSec = 30,
            )
        )

        assertNull(
            ConfigSecretCodec.validateMediaVaultPublishSettings(
                recordSizeMib = 2,
                policy = "round-robin",
                replicaCount = 2,
                uploadInflightParts = 4,
                uploadGlobalInflight = 8,
                uploadChannelInflight = 3,
                uploadPartBytes = 524288,
            )
        )
        assertNotNull(
            ConfigSecretCodec.validateMediaVaultPublishSettings(
                recordSizeMib = 8,
                policy = "round-robin",
                replicaCount = 2,
                uploadInflightParts = 4,
                uploadGlobalInflight = 8,
                uploadChannelInflight = 3,
                uploadPartBytes = 524288,
            )
        )
    }

    @Test
    fun doctorClassifierSeparatesNeedsSetupFromFail() {
        assertEquals(CheckSeverity.PASS, DoctorClassifier.classify("SQLite cipher", true, "ok"))
        assertEquals(CheckSeverity.NEEDS_SETUP, DoctorClassifier.classify("Verified channels", false, "0"))
        assertEquals(CheckSeverity.NEEDS_SETUP, DoctorClassifier.classify("Telegram configured", false, "not configured"))
        assertEquals(CheckSeverity.FAIL, DoctorClassifier.classify("FTS5 integrity", false, "corrupt virtual table"))
    }

    @Test
    fun readBoundedBytesRejectsOversizedPayload() {
        val exact = ByteArray(1024) { 1 }
        assertEquals(1024, readBoundedBytes(ByteArrayInputStream(exact), maxBytes = 1024).size)

        val tooBig = ByteArray(1025) { 2 }
        var thrown: MvException? = null
        try {
            readBoundedBytes(ByteArrayInputStream(tooBig), maxBytes = 1024)
        } catch (e: MvException) {
            thrown = e
        }
        assertNotNull(thrown)
        assertEquals("E_TOO_LARGE", thrown!!.code)
    }
}

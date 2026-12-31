package org.mediavault.publisher

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mediavault.shared.MvException

class MetaReviewHelperTest {

    @Test
    fun toExtractedMetaJsonNeverWritesUserProvenance() {
        val form = EditableMetaForm(
            kind = MetaFieldState("movie", "user"),
            primaryTitle = MetaFieldState("The Demo Film", "user"),
            year = MetaFieldState("2024", MetaReviewHelper.PROVENANCE_CONFIRMED),
            resolution = MetaFieldState("1080p", MetaReviewHelper.PROVENANCE_FILENAME),
            codec = MetaFieldState("h265", "user"),
            audioLangs = MetaFieldState("eng, spa", "user"),
            subtitleLangs = MetaFieldState("eng", MetaReviewHelper.PROVENANCE_CONFIRMED),
            durationSeconds = MetaFieldState("5400", MetaReviewHelper.PROVENANCE_CONFIRMED),
        )

        val out = MetaReviewHelper.toExtractedMetaJson(form)
        assertFalse("Must never write invalid serde variant 'user'", out.contains(""""provenance": "user""""))
        assertFalse("Must never write invalid serde variant 'user'", out.contains(""""provenance":"user""""))

        val parsedJson = JSONObject(out)
        assertEquals(MetaReviewHelper.PROVENANCE_CONFIRMED, parsedJson.getJSONObject("kind").getString("provenance"))
        assertEquals(MetaReviewHelper.PROVENANCE_CONFIRMED, parsedJson.getJSONObject("primary_title").getString("provenance"))
        assertEquals(MetaReviewHelper.PROVENANCE_FILENAME, parsedJson.getJSONObject("resolution").getString("provenance"))
        assertEquals("eng", parsedJson.getJSONObject("audio_langs").getJSONArray("value").getString(0))
        assertEquals("spa", parsedJson.getJSONObject("audio_langs").getJSONArray("value").getString(1))
        assertEquals(5400.0, parsedJson.getJSONObject("duration_seconds").getDouble("value"), 0.01)
    }

    @Test
    fun mergeAiMetaPreservesConfirmedFieldsWhenNotOverriding() {
        val current = EditableMetaForm(
            kind = MetaFieldState("movie", MetaReviewHelper.PROVENANCE_CONFIRMED),
            primaryTitle = MetaFieldState("Publisher Exact Title", MetaReviewHelper.PROVENANCE_CONFIRMED),
            year = MetaFieldState("", MetaReviewHelper.PROVENANCE_UNKNOWN),
            resolution = MetaFieldState("720p", MetaReviewHelper.PROVENANCE_FILENAME),
        )

        val aiJson = """
            {
              "kind": "series",
              "title": {
                "primary_title": "AI Overwritten Title",
                "year": 2021,
                "external_ids": [{"provider": "imdb", "id": "tt1234567"}]
              },
              "release": {
                "video": [{"resolution": "1080p", "codec": "hevc", "hdr": "hdr10", "source": "webdl"}],
                "audio": [{"lang_bcp47": "en"}, {"lang_bcp47": "ja"}],
                "subtitles": [{"lang_bcp47": "en"}],
                "edition": "Director's Cut",
                "release_group": "GRP",
                "container": "mkv"
              },
              "warnings": ["uncertain year"]
            }
        """.trimIndent()

        val result = MetaReviewHelper.mergeAiMeta(current, aiJson, overrideConfirmed = false)
        assertEquals("Publisher Exact Title", result.form.primaryTitle.value)
        assertEquals(MetaReviewHelper.PROVENANCE_CONFIRMED, result.form.primaryTitle.provenance)
        assertEquals("2021", result.form.year.value)
        assertEquals(MetaReviewHelper.PROVENANCE_AI, result.form.year.provenance)
        assertEquals("tt1234567", result.form.imdbId.value)
        assertEquals("1080p", result.form.resolution.value)
        assertEquals("en, ja", result.form.audioLangs.value)
        assertEquals(listOf("uncertain year"), result.warnings)
    }

    @Test
    fun parseFloodWaitSecondsAndChecklistProgress() {
        val err = MvException("""{"domain":"tg","code":"FLOOD_WAIT","kind":"rate_limit","detail":"FLOOD_WAIT_120 before retry","retriable":true}""")
        assertEquals(120, MetaReviewHelper.parseFloodWaitSeconds(err))

        val steps = MetaReviewHelper.buildSetupChecklist(
            hasIdentity = true,
            backedUp = false,
            hasTelegram = true,
            hasMetadataChannel = true,
            hasStorageChannel = false,
            hasConfirmedChannel = false,
            hasRelease = false,
            onOpenIdentity = {},
            onOpenTelegram = {},
            onOpenChannels = {},
            onOpenAddMedia = {},
        )
        assertEquals(5, steps.size)
        assertEquals(2, steps.count { it.done })
        assertTrue(steps.first { it.id == "identity" }.done)
        assertFalse(steps.first { it.id == "backup" }.done)
    }

    @Test
    fun normalizePhoneNumberPreservesPlusAndStripsFormatting() {
        assertEquals("+15551234567", MetaReviewHelper.normalizePhoneNumber(" +1 (555) 123-4567 "))
        assertEquals("15551234567", MetaReviewHelper.normalizePhoneNumber("1-555-123-4567"))
        assertEquals("", MetaReviewHelper.normalizePhoneNumber("   "))
    }

    @Test
    fun isAiConfiguredAndReleasePublishedHelpersWork() {
        val disabledCfg = """
            [ai]
            enabled = false
            model = "openrouter/free"
            api_key = "sk-or-test"
        """.trimIndent()
        assertFalse(MetaReviewHelper.isAiConfigured(disabledCfg))

        val enabledCfg = """
            [ai]
            enabled = true
            model = "openrouter/free"
            api_key = "sk-or-test"
        """.trimIndent()
        assertTrue(MetaReviewHelper.isAiConfigured(enabledCfg))

        assertTrue(MetaReviewHelper.isReleasePublished(emptyList(), "active"))
        assertFalse(MetaReviewHelper.isReleasePublished(emptyList(), "staged"))
        assertTrue(
            MetaReviewHelper.isReleasePublished(
                listOf(JSONObject("""{"state":"verified"}""")),
                "staged",
            )
        )
        assertFalse(
            MetaReviewHelper.isReleasePublished(
                listOf(JSONObject("""{"state":"uploading"}""")),
                "staged",
            )
        )
    }

    @Test
    fun mergeAiMetaCapturesVideoCodecHdrSourceAcrossMultipleTracksAndRetainsRawJson() {
        val aiJson = """
            {
              "kind": "movie",
              "title": {"primary_title": "Multi Track Film", "original_title": "Film Original", "year": 2025},
              "release": {
                "video": [
                  {"resolution": "2160p", "codec": "hevc", "hdr": "dolby_vision", "source": "remux", "width": 3840, "height": 2160, "frame_rate": 23.976},
                  {"resolution": "1080p", "codec": "av1", "hdr": "hdr10", "source": "webdl"}
                ],
                "audio": [{"codec": "truehd", "channels": "7.1", "atmos": true, "lang_bcp47": "en"}],
                "subtitles": [{"format": "pgs", "forced": true, "lang_bcp47": "en"}]
              },
              "confidence": {"title": 0.96}
            }
        """.trimIndent()

        val result = MetaReviewHelper.mergeAiMeta(EditableMetaForm(), aiJson, overrideConfirmed = true)
        assertEquals(aiJson, result.form.aiRawJson)
        val v1 = result.form.aiExtras.first { it.startsWith("video track 1:") }
        assertTrue(v1.contains("hevc"))
        assertTrue(v1.contains("dolby_vision"))
        assertTrue(v1.contains("remux"))
        assertTrue(v1.contains("3840×2160"))

        val v2 = result.form.aiExtras.first { it.startsWith("video track 2:") }
        assertTrue(v2.contains("av1"))
        assertTrue(v2.contains("hdr10"))
        assertTrue(v2.contains("webdl"))

        val evidence = MetaReviewHelper.buildAiEvidenceRows(result.form.aiRawJson)
        assertTrue(evidence.any { it.section == "Identity" && it.label == "Original title" && it.value == "Film Original" })
        assertTrue(evidence.any { it.section == "Tracks" && it.label == "Video 1" && it.value.contains("dolby_vision") })
        assertTrue(evidence.any { it.section == "Tracks" && it.label == "Video 2" && it.value.contains("av1") })
        assertTrue(evidence.any { it.section == "Confidence" && it.label == "title" })

        val summary = MetaReviewHelper.buildStageSummary(result.form)
        assertTrue(summary.contains("Multi Track Film (2025)"))
        assertTrue(summary.contains("2160p"))
        assertTrue(summary.contains("AI snapshot attached"))
    }

    @Test
    fun statusFilterAliasAndPageRaceGuardWork() {
        assertEquals("active", statusFilterForLabel("Published"))
        assertEquals("failed", statusFilterForLabel("Needs attention"))
        assertEquals("staged", statusFilterForLabel("Draft / Staged"))
        assertEquals("publishing", statusFilterForLabel("Publishing"))
        assertEquals("withdrawn", statusFilterForLabel("Withdrawn"))
        assertEquals("", statusFilterForLabel("All"))

        assertTrue(shouldApplyPageResult(expectedGen = 3L, currentGen = 3L, expectedKey = "Published|dune", currentKey = "Published|dune"))
        assertFalse(shouldApplyPageResult(expectedGen = 2L, currentGen = 3L, expectedKey = "Published|dune", currentKey = "Published|dune"))
        assertFalse(shouldApplyPageResult(expectedGen = 3L, currentGen = 3L, expectedKey = "Published|du", currentKey = "Published|dune"))
    }

    @Test
    fun jobRetryResetFailureNeverStartsService() {
        var started = false
        var seenError: Throwable? = null
        val ok = executeJobRetryAndStart(
            reset = { throw RuntimeException("sqlite busy") },
            onStart = { started = true },
            onError = { seenError = it },
        )
        assertFalse(ok)
        assertFalse("Service must NOT start when jobRetry fails", started)
        assertEquals("sqlite busy", seenError?.message)

        var startedAfterOk = false
        val ok2 = executeJobRetryAndStart(
            reset = { },
            onStart = { startedAfterOk = true },
            onError = { seenError = it },
        )
        assertTrue(ok2)
        assertTrue(startedAfterOk)
    }

    @Test
    fun formatJobReplicaSummaryDistinguishesObjectsFromReplicasAndCounts() {
        val g = ReleaseJobGroup(
            releaseId = "rl_1",
            title = "Test Film",
            rows = emptyList(),
            verifiedCount = 2,
            totalCount = 4,
            uploadingCount = 1,
            failedCount = 1,
            pendingCount = 0,
            maxNextPart = 0L,
            distinctObjectCount = 2,
            verifiedObjectCount = 1,
            releaseStatus = "publishing",
            lastError = "FLOOD_WAIT_30",
        )
        val summary = formatJobReplicaSummary(g)
        assertTrue(summary.contains("2/4 replica uploads verified"))
        assertTrue(summary.contains("1/2 objects"))
        assertTrue(summary.contains("1 active"))
        assertTrue(summary.contains("1 failed"))
    }

    @Test
    fun parseAiKeyConfiguredHandlesObjectAndNull() {
        val cfgTrue = JSONObject("""{"ai":{"api_key":{"configured":true}}}""")
        val cfgFalse = JSONObject("""{"ai":{"api_key":{"configured":false}}}""")
        val cfgNull = JSONObject("""{"ai":{"api_key":null}}""")
        val cfgMissing = JSONObject("""{"ai":{}}""")
        val cfgEmpty = JSONObject("""{}""")

        assertTrue(org.mediavault.publisher.screens.parseAiKeyConfigured(cfgTrue))
        assertFalse(org.mediavault.publisher.screens.parseAiKeyConfigured(cfgFalse))
        assertFalse(org.mediavault.publisher.screens.parseAiKeyConfigured(cfgNull))
        assertFalse(org.mediavault.publisher.screens.parseAiKeyConfigured(cfgMissing))
        assertFalse(org.mediavault.publisher.screens.parseAiKeyConfigured(cfgEmpty))
    }
}

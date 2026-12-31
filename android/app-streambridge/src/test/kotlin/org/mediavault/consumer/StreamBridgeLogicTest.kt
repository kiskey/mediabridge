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

    @Test
    fun appendTitlesPageDeduplicatesAndPreservesOrder() {
        fun title(id: String, name: String, year: Int? = null, res: String? = null, hdr: Boolean = false, size: Long = 0L) =
            org.mediavault.shared.SbCatalogTitle(
                titleId = id,
                kind = "movie",
                primaryTitle = name,
                year = year,
                posterUrl = null,
                releaseCount = 1L,
                publisherCount = 1L,
                episodeCount = 0L,
                totalSize = size,
                bestResolution = res,
                isHdr = hdr,
            )

        val page1 = listOf(title("t1", "Alpha"), title("t2", "Beta"))
        val page2 = listOf(title("t2", "Beta Duplicate"), title("t3", "Gamma"))
        val merged = appendTitlesPage(page1, page2)
        assertEquals(listOf("t1", "t2", "t3"), merged.map { it.titleId })
        assertEquals("Beta", merged[1].primaryTitle)
        assertEquals(listOf("t1", "t2"), appendTitlesPage(emptyList(), listOf(title("t1", "A"), title("t1", "A2"), title("t2", "B"))).map { it.titleId })
    }

    @Test
    fun resolutionRankAndSortCatalogTitlesOrderCorrectly() {
        assertTrue(resolutionRank("4320p") > resolutionRank("2160p"))
        assertTrue(resolutionRank("4K UHD") == resolutionRank("2160p"))
        assertTrue(resolutionRank("1080p") > resolutionRank("720p"))
        assertTrue(resolutionRank("480p") > resolutionRank("360p"))
        assertEquals(0, resolutionRank(null))

        val a = org.mediavault.shared.SbCatalogTitle("a", "movie", "Zulu", 2020, null, 1, 1, 0, 100L, "1080p", false)
        val b = org.mediavault.shared.SbCatalogTitle("b", "movie", "Alpha", 2024, null, 1, 1, 0, 500L, "2160p", true)
        val c = org.mediavault.shared.SbCatalogTitle("c", "movie", "Bravo", 2024, null, 1, 1, 0, 300L, "2160p", false)

        assertEquals(listOf("b", "c", "a"), sortCatalogTitles(listOf(a, b, c), SbLibrarySort.TITLE).map { it.titleId })
        assertEquals(listOf("b", "c", "a"), sortCatalogTitles(listOf(a, b, c), SbLibrarySort.YEAR).map { it.titleId })
        assertEquals(listOf("b", "c", "a"), sortCatalogTitles(listOf(a, c, b), SbLibrarySort.QUALITY).map { it.titleId })
        assertEquals(listOf("b", "c", "a"), sortCatalogTitles(listOf(a, c, b), SbLibrarySort.SIZE).map { it.titleId })
    }

    @Test
    fun groupEpisodesJsonSupportsNestedCopiesAndFlatFallbackInAscendingOrder() {
        val nested = org.json.JSONArray(
            """
            [
              {
                "season": 2,
                "episode": 1,
                "title": "Return",
                "release_id": "r_s2e1_a",
                "copies": [
                  {"release_id": "r_s2e1_a", "publisher_id": "pub1", "resolution": "2160p", "codec": "hevc", "hdr": "hdr10", "size": 2000},
                  {"release_id": "r_s2e1_b", "publisher_id": "pub2", "resolution": "1080p", "codec": "h264", "hdr": null, "size": 1000},
                  {"release_id": "r_s2e1_a", "publisher_id": "pub1", "resolution": "2160p", "codec": "hevc", "hdr": "hdr10", "size": 2000}
                ]
              },
              {
                "season": 1,
                "episode": 2,
                "title": "Second",
                "release_id": "r_s1e2"
              }
            ]
            """.trimIndent(),
        )
        val groupedNested = org.mediavault.consumer.screens.groupEpisodesJson(nested)
        assertEquals(listOf(1 to 2, 2 to 1), groupedNested.map { it.season to it.episode })
        assertEquals(2, groupedNested[1].copies.size)
        assertEquals(listOf("r_s2e1_a", "r_s2e1_b"), groupedNested[1].copies.map { it.releaseId })
        assertEquals("2160p", groupedNested[1].copies[0].resolution)

        val flat = org.json.JSONArray(
            """
            [
              {"season": 1, "episode": 1, "title": "Episode 1", "release_id": "r1", "publisher_id": "p1", "resolution": "720p", "size": 500},
              {"season": 1, "episode": 1, "title": "Pilot", "release_id": "r2", "publisher_id": "p2", "resolution": "1080p", "size": 900},
              {"season": 1, "episode": 1, "title": "Pilot", "release_id": "r1", "publisher_id": "p1", "resolution": "720p", "size": 500}
            ]
            """.trimIndent(),
        )
        val groupedFlat = org.mediavault.consumer.screens.groupEpisodesJson(flat)
        assertEquals(1, groupedFlat.size)
        assertEquals("Pilot", groupedFlat[0].title)
        assertEquals(2, groupedFlat[0].copies.size)
        assertEquals(listOf("r1", "r2"), groupedFlat[0].copies.map { it.releaseId })
    }

    @Test
    fun sortWireAndPublisherSortCoverAllEnumValues() {
        assertEquals("title", sortWire(SbLibrarySort.TITLE))
        assertEquals("year", sortWire(SbLibrarySort.YEAR))
        assertEquals("quality", sortWire(SbLibrarySort.QUALITY))
        assertEquals("size", sortWire(SbLibrarySort.SIZE))
        assertEquals("publisher", sortWire(SbLibrarySort.PUBLISHER))

        val onePub = org.mediavault.shared.SbCatalogTitle("a", "movie", "Alpha", 2020, null, 1, 1, 0, 100L, "1080p", false)
        val threePubs = org.mediavault.shared.SbCatalogTitle("b", "movie", "Zulu", 2020, null, 3, 3, 0, 300L, "1080p", false)
        val twoPubs = org.mediavault.shared.SbCatalogTitle("c", "movie", "Beta", 2020, null, 2, 2, 0, 200L, "1080p", false)
        assertEquals(
            listOf("b", "c", "a"),
            sortCatalogTitles(listOf(onePub, threePubs, twoPubs), SbLibrarySort.PUBLISHER).map { it.titleId },
        )
    }

    @Test
    fun computeRetryDelayMsHonorsFloorAndAddsJitter() {
        assertEquals(5_250L, org.mediavault.consumer.screens.computeRetryDelayMs(5L, jitterMs = 250L))
        assertEquals(1_000L, org.mediavault.consumer.screens.computeRetryDelayMs(0L, jitterMs = -100L))
        val sampled = org.mediavault.consumer.screens.computeRetryDelayMs(4L)
        assertTrue(sampled >= 4_250L)
        assertTrue(sampled < 5_250L)
    }

    @Test
    fun groupEpisodesBySeasonAndSelectBestCopyOrderCorrectly() {
        val copy720 = org.mediavault.consumer.screens.EpisodeCopyUi("r720", "p1", "720p", "h264", null, 500L)
        val copy4kSdr = org.mediavault.consumer.screens.EpisodeCopyUi("r4k_sdr", "p2", "2160p", "hevc", null, 2_000L)
        val copy4kHdr = org.mediavault.consumer.screens.EpisodeCopyUi("r4k_hdr", "p3", "2160p", "hevc", "hdr10", 1_800L)
        val epS2E2 = org.mediavault.consumer.screens.GroupedEpisode(2, 2, "S2E2", "r720", listOf(copy720))
        val epS1E2 = org.mediavault.consumer.screens.GroupedEpisode(1, 2, "S1E2", "r720", listOf(copy720, copy4kSdr, copy4kHdr))
        val epS1E1 = org.mediavault.consumer.screens.GroupedEpisode(1, 1, "S1E1", "r720", listOf(copy720))

        val seasons = org.mediavault.consumer.screens.groupEpisodesBySeason(listOf(epS2E2, epS1E2, epS1E1))
        assertEquals(listOf(1, 2), seasons.map { it.first })
        assertEquals(listOf(1, 2), seasons[0].second.map { it.episode })
        assertEquals("r4k_hdr", org.mediavault.consumer.screens.selectBestEpisodeCopy(epS1E2.copies)?.releaseId)
        assertNull(org.mediavault.consumer.screens.selectBestEpisodeCopy(emptyList()))
    }

    @Test
    fun parseRetryAfterHeaderSecondsHandlesCaseNullKeysAndClamping() {
        assertEquals(
            5L,
            org.mediavault.consumer.screens.parseRetryAfterHeaderSeconds(mapOf("Retry-After" to listOf("5"))),
        )
        assertEquals(
            12L,
            org.mediavault.consumer.screens.parseRetryAfterHeaderSeconds(mapOf("retry-after" to listOf(" 12 "))),
        )
        assertEquals(
            60L,
            org.mediavault.consumer.screens.parseRetryAfterHeaderSeconds(
                mapOf<String?, List<String>>(
                    null to listOf("HTTP/1.1 503"),
                    "retry-after" to listOf("999"),
                )
            ),
        )
        assertEquals(
            1L,
            org.mediavault.consumer.screens.parseRetryAfterHeaderSeconds(mapOf("Retry-After" to listOf("0"))),
        )
        assertNull(org.mediavault.consumer.screens.parseRetryAfterHeaderSeconds(mapOf("Retry-After" to listOf("abc"))))
        assertNull(org.mediavault.consumer.screens.parseRetryAfterHeaderSeconds(emptyMap<String, List<String>>()))
        assertNull(org.mediavault.consumer.screens.parseRetryAfterHeaderSeconds(null))
    }

    @Test
    fun serveCoordinatorOnStoppedClearsRunningState() {
        ServeCoordinator.onUpdated(
            org.mediavault.core.ServeStatusInfo(
                running = true,
                bind = "127.0.0.1",
                port = 9750,
                stremioUrl = "http://127.0.0.1:9750/stremio/manifest.json",
                lan = false,
            ),
        )
        assertTrue(ServeCoordinator.state.value.running)

        ServeCoordinator.onStopped("Local add-on server stopped")
        assertFalse(ServeCoordinator.state.value.running)
        assertFalse(ServeCoordinator.state.value.starting)
        assertEquals("Local add-on server stopped", ServeCoordinator.state.value.error)
    }

    @Test
    fun cooldownAwareLoadErrorPolicyFailsFastOn404AndHonorsRetryAfterOn503() {
        val policy = org.mediavault.consumer.screens.CooldownAwareLoadErrorPolicy()
        assertEquals(12, policy.getMinimumLoadableRetryCount(androidx.media3.common.C.DATA_TYPE_MEDIA))

        for (code in listOf(404, 410, 416)) {
            assertEquals(
                "HTTP $code must fail fast with TIME_UNSET",
                androidx.media3.common.C.TIME_UNSET,
                org.mediavault.consumer.screens.resolveHttpRetryDelayMs(
                    errorCount = 1,
                    responseCode = code,
                    headerFields = emptyMap(),
                ),
            )
        }

        assertEquals(
            7_000L,
            org.mediavault.consumer.screens.resolveHttpRetryDelayMs(
                errorCount = 1,
                responseCode = 503,
                headerFields = mapOf("Retry-After" to listOf("7")),
            ),
        )
        assertEquals(
            300_000L,
            org.mediavault.consumer.screens.resolveHttpRetryDelayMs(
                errorCount = 1,
                responseCode = 503,
                headerFields = mapOf("retry-after" to listOf("300")),
            ),
        )
        assertNull(
            org.mediavault.consumer.screens.resolveHttpRetryDelayMs(
                errorCount = 1,
                responseCode = 502,
                headerFields = emptyMap(),
            ),
        )
        assertEquals(
            androidx.media3.common.C.TIME_UNSET,
            org.mediavault.consumer.screens.resolveHttpRetryDelayMs(
                errorCount = 13,
                responseCode = 503,
                headerFields = mapOf("Retry-After" to listOf("5")),
            ),
        )
    }
}

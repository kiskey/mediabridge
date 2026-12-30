package org.mediavault.shared

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AndroidDtosTest {

    @Test
    fun nostrRelayOptionsParsesValidPartialAndNullFields() {
        val full = NostrRelayOptions.parse(
            """
            {
              "enabled": true,
              "mode": "USER",
              "app_root_relays": ["wss://root1.example.com", " ", null],
              "app_relay_pool": ["wss://pool1.example.com"],
              "user_root_relays": ["wss://custom.example.com"],
              "user_relay_pool": [],
              "shard_count": 4,
              "relays_per_shard": 2,
              "write_quorum_root": 1,
              "write_quorum_shard": 2
            }
            """.trimIndent(),
        )
        assertTrue(full.enabled)
        assertEquals("user", full.mode)
        assertEquals(listOf("wss://root1.example.com"), full.appRootRelays)
        assertEquals(listOf("wss://pool1.example.com"), full.appRelayPool)
        assertEquals(listOf("wss://custom.example.com"), full.userRootRelays)
        assertTrue(full.userRelayPool.isEmpty())
        assertEquals(4, full.shardCount)
        assertEquals(2, full.relaysPerShard)
        assertEquals(1, full.writeQuorumRoot)
        assertEquals(2, full.writeQuorumShard)

        val partial = NostrRelayOptions.parse("""{"mode": null}""")
        assertTrue(partial.enabled)
        assertEquals("app", partial.mode)
        assertTrue(partial.appRootRelays.isEmpty())
        assertEquals(0, partial.shardCount)
    }

    @Test
    fun nostrRelayOptionsRejectsMalformedJson() {
        var thrown: MvException? = null
        try {
            NostrRelayOptions.parse("{not-json")
        } catch (e: MvException) {
            thrown = e
        }
        assertNotNull(thrown)
        assertEquals("E_JSON", thrown!!.code)
    }

    @Test
    fun mvLibraryPageParsesValidPartialAndMalformedJson() {
        val page = MvLibraryPage.parse(
            """
            {
              "rows": [{"release_id":"r1","title":"Film One"}, null, {"release_id":"r2","title":"Film Two"}],
              "skip": 20,
              "has_more": true,
              "total_matching": 150
            }
            """.trimIndent(),
        )
        assertEquals(2, page.rows.size)
        assertEquals("r1", page.rows[0].optString("release_id"))
        assertEquals(20, page.skip)
        assertTrue(page.hasMore)
        assertEquals(150, page.totalMatching)

        val defaults = MvLibraryPage.parse("""{"skip": -5}""")
        assertTrue(defaults.rows.isEmpty())
        assertEquals(0, defaults.skip)
        assertFalse(defaults.hasMore)
        assertEquals(0, defaults.totalMatching)

        var thrown: MvException? = null
        try {
            MvLibraryPage.parse("[]")
        } catch (e: MvException) {
            thrown = e
        }
        assertNotNull(thrown)
        assertEquals("E_JSON", thrown!!.code)
    }

    @Test
    fun sbCatalogTitleAndPageParseValidNullAndMalformedJson() {
        val page = SbCatalogTitlePage.parse(
            """
            {
              "rows": [
                {
                  "title_id": "tt001",
                  "kind": "series",
                  "primary_title": "Sample Show",
                  "year": 2024,
                  "poster_url": "https://img.example.com/poster.jpg",
                  "release_count": 5,
                  "publisher_count": 2,
                  "episode_count": 10,
                  "total_size": 10485760,
                  "best_resolution": "2160p",
                  "is_hdr": true
                },
                {
                  "title_id": "tt002",
                  "kind": null,
                  "primary_title": null,
                  "year": null,
                  "poster_url": "null",
                  "best_resolution": "",
                  "is_hdr": false
                }
              ],
              "skip": 0,
              "has_more": true,
              "total_matching": 42
            }
            """.trimIndent(),
        )
        assertEquals(2, page.rows.size)
        assertTrue(page.hasMore)
        assertEquals(42, page.totalMatching)

        val first = page.rows[0]
        assertEquals("tt001", first.titleId)
        assertEquals("series", first.kind)
        assertEquals("Sample Show", first.primaryTitle)
        assertEquals(2024, first.year)
        assertEquals("https://img.example.com/poster.jpg", first.posterUrl)
        assertEquals(5L, first.releaseCount)
        assertEquals(2L, first.publisherCount)
        assertEquals(10L, first.episodeCount)
        assertEquals(10485760L, first.totalSize)
        assertEquals("2160p", first.bestResolution)
        assertTrue(first.isHdr)

        val second = page.rows[1]
        assertEquals("tt002", second.titleId)
        assertEquals("movie", second.kind)
        assertEquals("tt002", second.primaryTitle)
        assertNull(second.year)
        assertNull(second.posterUrl)
        assertNull(second.bestResolution)
        assertFalse(second.isHdr)

        var thrown: MvException? = null
        try {
            SbCatalogTitlePage.parse("{bad")
        } catch (e: MvException) {
            thrown = e
        }
        assertNotNull(thrown)
        assertEquals("E_JSON", thrown!!.code)
    }

    @Test
    fun mvJobGroupSummaryParsesListAndHandlesNullsAndMalformed() {
        val list = MvJobGroupSummary.parseList(
            """
            [
              {
                "release_id": "rel_1",
                "title": "Dune",
                "release_status": "publishing",
                "total_rows": 12,
                "verified_rows": 8,
                "running_rows": 2,
                "failed_rows": 1,
                "pending_rows": 1,
                "last_error": "FLOOD_WAIT_30",
                "updated_at": "2026-12-29T10:00:00Z"
              },
              {
                "release_id": "rel_2",
                "title": null,
                "release_status": null,
                "total_rows": -1,
                "last_error": null,
                "updated_at": ""
              }
            ]
            """.trimIndent(),
        )
        assertEquals(2, list.size)
        assertEquals("rel_1", list[0].releaseId)
        assertEquals("Dune", list[0].title)
        assertEquals("publishing", list[0].releaseStatus)
        assertEquals(12, list[0].totalRows)
        assertEquals(8, list[0].verifiedRows)
        assertEquals(2, list[0].runningRows)
        assertEquals(1, list[0].failedRows)
        assertEquals(1, list[0].pendingRows)
        assertEquals("FLOOD_WAIT_30", list[0].lastError)
        assertEquals("2026-12-29T10:00:00Z", list[0].updatedAt)

        assertEquals("rel_2", list[1].title)
        assertEquals("", list[1].releaseStatus)
        assertEquals(0, list[1].totalRows)
        assertNull(list[1].lastError)
        assertNull(list[1].updatedAt)

        var thrown: MvException? = null
        try {
            MvJobGroupSummary.parseList("{}")
        } catch (e: MvException) {
            thrown = e
        }
        assertNotNull(thrown)
        assertEquals("E_JSON", thrown!!.code)
    }

    @Test
    fun relayNormalizationPartitionMergeAndSerializationWork() {
        assertEquals(
            "wss://relay.example.com",
            normalizeRelayUrlForComparison("  WSS://Relay.Example.COM:443/ "),
        )
        assertEquals(
            "ws://127.0.0.1/nostr",
            normalizeRelayUrlForComparison("WS://127.0.0.1:80/nostr/"),
        )

        val appRelays = listOf("wss://a.example.com", "wss://b.example.com")
        // Empty saved list selects all app relays and no custom entries
        val defaultPart = partitionRelays(emptyList(), appRelays)
        assertEquals(appRelays.toSet(), defaultPart.selectedAppRelays)
        assertTrue(defaultPart.customRelays.isEmpty())

        // Mixed list partitions app relays canonically and deduplicates custom entries
        val part = partitionRelays(
            listOf(
                "WSS://A.EXAMPLE.COM:443/",
                "wss://custom.example.com",
                "wss://CUSTOM.example.com:443/",
            ),
            appRelays,
        )
        assertEquals(setOf("wss://a.example.com"), part.selectedAppRelays)
        assertEquals(listOf("wss://custom.example.com"), part.customRelays)

        val merged = mergeRelaySelections(
            selectedAppRelays = setOf("wss://a.example.com"),
            customText = "WSS://a.example.com:443/\nwss://custom.example.com\n\nwss://CUSTOM.example.com/",
        )
        assertEquals(listOf("wss://a.example.com", "wss://custom.example.com"), merged)

        val json = serializeRelayListJson(merged)
        assertEquals("""["wss://a.example.com","wss://custom.example.com"]""", json)
    }

    @Test
    fun mvJobGroupSummaryAndTitleGroupDtosParseObjectCountsAndEditions() {
        val jobs = MvJobGroupSummary.parseList(
            """
            [
              {
                "release_id": "rel_x",
                "title": "Replica Film",
                "release_status": "publishing",
                "total_rows": 4,
                "verified_rows": 2,
                "running_rows": 1,
                "failed_rows": 1,
                "pending_rows": 0,
                "distinct_object_count": 2,
                "verified_object_count": 1,
                "last_error": "flood wait 30s"
              },
              {
                "release_id": "rel_legacy",
                "total_rows": 2,
                "verified_rows": 2
              }
            ]
            """.trimIndent(),
        )
        assertEquals(2, jobs[0].distinctObjectCount)
        assertEquals(1, jobs[0].verifiedObjectCount)
        assertEquals(0, jobs[1].distinctObjectCount)
        assertEquals(0, jobs[1].verifiedObjectCount)

        val groups = MvTitleGroupPage.parse(
            """
            {
              "rows": [
                {
                  "title_id": "tt_1",
                  "primary_title": "Big Trilogy",
                  "kind": "movie",
                  "year": 2024,
                  "edition_count": 115,
                  "active_count": 111,
                  "publishing_count": 1,
                  "failed_count": 1,
                  "staged_count": 1,
                  "withdrawn_count": 1,
                  "latest_status": "publishing",
                  "last_published_at": "2026-12-01T00:00:00Z",
                  "verified_replica_count": 10,
                  "required_replica_count": 12,
                  "total_size": 999999,
                  "last_error": "timeout"
                }
              ],
              "skip": 0,
              "has_more": true,
              "total_matching": 2,
              "publishing_groups": 1,
              "failed_groups": 0,
              "staged_groups": 0,
              "active_groups": 1,
              "withdrawn_groups": 0
            }
            """.trimIndent(),
        )
        assertEquals(1, groups.rows.size)
        assertEquals(115, groups.rows[0].editionCount)
        assertEquals(1, groups.publishingGroups)
        assertEquals(10, groups.rows[0].verifiedReplicaCount)
        assertEquals(12, groups.rows[0].requiredReplicaCount)
        assertEquals("timeout", groups.rows[0].lastError)

        val editions = MvTitleEditionPage.parse(
            """
            {
              "title_id": "tt_1",
              "rows": [
                {
                  "release_id": "rl_1",
                  "title_id": "tt_1",
                  "label": "4K Remux",
                  "original_filename": "big.mkv",
                  "resolution": "2160p",
                  "codec": "hevc",
                  "hdr": "HDR10",
                  "container": "mkv",
                  "file_size": 4096,
                  "status": "active",
                  "verified_replica_count": 2,
                  "required_replica_count": 2,
                  "last_error": null,
                  "published_at": "2026-12-01T00:00:00Z",
                  "manifest_hash": "abc",
                  "record_count": 16,
                  "distinct_object_count": 1
                }
              ],
              "skip": 0,
              "has_more": false,
              "total_matching": 1
            }
            """.trimIndent(),
        )
        assertEquals("tt_1", editions.titleId)
        assertEquals("4K Remux", editions.rows[0].label)
        assertEquals("2160p", editions.rows[0].resolution)
        assertEquals("mkv", editions.rows[0].container)
        assertEquals(1, editions.rows[0].distinctObjectCount)
    }
}

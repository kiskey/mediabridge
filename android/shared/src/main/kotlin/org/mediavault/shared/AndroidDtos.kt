package org.mediavault.shared

import org.json.JSONArray
import org.json.JSONObject

/**
 * Shared alias so screens referencing `org.mediavault.shared.SettingsSnapshot`
 * resolve to the canonical definition in `org.mediavault.core`.
 */
typealias SettingsSnapshot = org.mediavault.core.SettingsSnapshot

/**
 * Partitioned relay selection keeping app-provided checkboxes and custom-only
 * text input as a single source of truth (Audit §3.2).
 */
data class RelaySelectionPartition(
    val selectedAppRelays: Set<String>,
    val customRelays: List<String>,
)

/**
 * Canonical client-side relay URL normalization used for deduplication and
 * partitioning before Rust's authoritative validation runs.
 */
fun normalizeRelayUrlForComparison(raw: String): String {
    val trimmed = raw.trim()
    if (trimmed.isEmpty()) return ""
    val lowerSchemeEnd = trimmed.indexOf("://")
    if (lowerSchemeEnd <= 0) return trimmed.lowercase()
    val scheme = trimmed.substring(0, lowerSchemeEnd).lowercase()
    val rest = trimmed.substring(lowerSchemeEnd + 3)
    val slashIdx = rest.indexOf('/')
    val authority = (if (slashIdx >= 0) rest.substring(0, slashIdx) else rest).lowercase()
    val rawPath = if (slashIdx >= 0) rest.substring(slashIdx) else ""
    val strippedAuthority = when {
        scheme == "wss" && authority.endsWith(":443") -> authority.dropLast(4)
        scheme == "ws" && authority.endsWith(":80") -> authority.dropLast(3)
        else -> authority
    }
    val normPath = rawPath.trimEnd('/')
    return "$scheme://$strippedAuthority$normPath"
}

/**
 * Splits a saved user relay list into:
 * - [RelaySelectionPartition.selectedAppRelays]: app-provided URLs currently enabled
 * - [RelaySelectionPartition.customRelays]: genuinely custom URLs NOT in [appRelays]
 *
 * When [savedUserRelays] is empty, defaults to selecting all [appRelays] with no custom entries.
 */
fun partitionRelays(
    savedUserRelays: List<String>,
    appRelays: List<String>,
): RelaySelectionPartition {
    if (savedUserRelays.isEmpty()) {
        return RelaySelectionPartition(
            selectedAppRelays = appRelays.toSet(),
            customRelays = emptyList(),
        )
    }
    val appByNorm = appRelays.associateBy { normalizeRelayUrlForComparison(it) }
    val selectedApp = linkedSetOf<String>()
    val custom = mutableListOf<String>()
    val seenCustom = linkedSetOf<String>()
    for (entry in savedUserRelays) {
        val trimmed = entry.trim()
        if (trimmed.isEmpty()) continue
        val norm = normalizeRelayUrlForComparison(trimmed)
        val appCanonical = appByNorm[norm]
        if (appCanonical != null) {
            selectedApp.add(appCanonical)
        } else if (seenCustom.add(norm)) {
            custom.add(trimmed)
        }
    }
    return RelaySelectionPartition(
        selectedAppRelays = selectedApp,
        customRelays = custom,
    )
}

/**
 * Combines checked app-provided relays and custom free-text entries with
 * canonical case/port/slash deduplication (Audit §3.2).
 */
fun mergeRelaySelections(
    selectedAppRelays: Set<String>,
    customText: String,
): List<String> {
    val result = mutableListOf<String>()
    val seen = linkedSetOf<String>()
    fun addIfNew(raw: String) {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return
        val key = normalizeRelayUrlForComparison(trimmed)
        if (seen.add(key)) {
            result.add(trimmed)
        }
    }
    selectedAppRelays.forEach(::addIfNew)
    customText.lineSequence().forEach(::addIfNew)
    return result
}

/**
 * Serializes a relay URL list as a standalone JSON array string for JNI (Audit §3.1).
 */
fun serializeRelayListJson(relays: List<String>): String = JSONArray(relays).toString()

/**
 * Shared DTO for `NostrRelayOptionsDto` in `crates/mv-android/src/types.rs` (Audit §2.1).
 */
data class NostrRelayOptions(
    val enabled: Boolean,
    /** "app" (built-in topology) or "user" (explicit lists). */
    val mode: String,
    val appRootRelays: List<String>,
    val appRelayPool: List<String>,
    val userRootRelays: List<String>,
    val userRelayPool: List<String>,
    val shardCount: Int,
    val relaysPerShard: Int,
    val writeQuorumRoot: Int,
    val writeQuorumShard: Int,
) {
    companion object {
        private fun parseStringArray(obj: JSONObject, key: String): List<String> {
            val arr = obj.optJSONArray(key) ?: return emptyList()
            return buildList {
                for (i in 0 until arr.length()) {
                    if (!arr.isNull(i)) {
                        val v = arr.optString(i).trim()
                        if (v.isNotEmpty()) add(v)
                    }
                }
            }
        }

        fun parse(json: String): NostrRelayOptions {
            val o = try {
                JSONObject(json)
            } catch (e: Exception) {
                throw MvException(
                    """{"domain":"mv","code":"E_JSON","kind":"runtime","detail":${escapeJsonString("Malformed NostrRelayOptions JSON: ${e.message}")},"retriable":false}"""
                )
            }
            val rawMode = if (o.isNull("mode")) "app" else o.optString("mode", "app").trim().lowercase()
            val mode = if (rawMode == "user") "user" else "app"
            return NostrRelayOptions(
                enabled = o.optBoolean("enabled", true),
                mode = mode,
                appRootRelays = parseStringArray(o, "app_root_relays"),
                appRelayPool = parseStringArray(o, "app_relay_pool"),
                userRootRelays = parseStringArray(o, "user_root_relays"),
                userRelayPool = parseStringArray(o, "user_relay_pool"),
                shardCount = o.optInt("shard_count", 0),
                relaysPerShard = o.optInt("relays_per_shard", 0),
                writeQuorumRoot = o.optInt("write_quorum_root", 0),
                writeQuorumShard = o.optInt("write_quorum_shard", 0),
            )
        }
    }
}

/**
 * Shared DTO for `LibraryPageDto` in `crates/mv-android/src/types.rs` (Audit §2.1).
 */
data class MvLibraryPage(
    val rows: List<JSONObject>,
    val skip: Int,
    val hasMore: Boolean,
    val totalMatching: Int,
) {
    companion object {
        fun parse(json: String): MvLibraryPage {
            val o = try {
                JSONObject(json)
            } catch (e: Exception) {
                throw MvException(
                    """{"domain":"mv","code":"E_JSON","kind":"runtime","detail":${escapeJsonString("Malformed MvLibraryPage JSON: ${e.message}")},"retriable":false}"""
                )
            }
            val arr = o.optJSONArray("rows") ?: JSONArray()
            val rows = buildList {
                for (i in 0 until arr.length()) {
                    arr.optJSONObject(i)?.let(::add)
                }
            }
            return MvLibraryPage(
                rows = rows,
                skip = o.optInt("skip", 0).coerceAtLeast(0),
                hasMore = o.optBoolean("has_more", false),
                totalMatching = o.optInt("total_matching", rows.size).coerceAtLeast(0),
            )
        }
    }
}

/**
 * Shared DTO for `CatalogTitleDto` in `crates/mv-android/src/types.rs` (Audit §2.1).
 */
data class SbCatalogTitle(
    val titleId: String,
    val kind: String,
    val primaryTitle: String,
    val year: Int?,
    val posterUrl: String?,
    val releaseCount: Long,
    val publisherCount: Long,
    val episodeCount: Long,
    val totalSize: Long,
    val bestResolution: String?,
    val isHdr: Boolean,
) {
    companion object {
        fun fromJsonObject(o: JSONObject): SbCatalogTitle {
            val tid = if (o.isNull("title_id")) "" else o.optString("title_id")
            val kind = if (o.isNull("kind")) "movie" else o.optString("kind", "movie").ifBlank { "movie" }
            val title = if (o.isNull("primary_title")) tid else o.optString("primary_title").ifBlank { tid }
            val year = if (!o.has("year") || o.isNull("year")) null else o.optInt("year", 0).takeIf { it > 0 }
            val posterUrl = if (!o.has("poster_url") || o.isNull("poster_url")) null else o.optString("poster_url").takeIf { it.isNotBlank() && it != "null" }
            val bestRes = if (!o.has("best_resolution") || o.isNull("best_resolution")) null else o.optString("best_resolution").takeIf { it.isNotBlank() && it != "null" }
            return SbCatalogTitle(
                titleId = tid,
                kind = kind,
                primaryTitle = title,
                year = year,
                posterUrl = posterUrl,
                releaseCount = o.optLong("release_count", 0L).coerceAtLeast(0L),
                publisherCount = o.optLong("publisher_count", 0L).coerceAtLeast(0L),
                episodeCount = o.optLong("episode_count", 0L).coerceAtLeast(0L),
                totalSize = o.optLong("total_size", 0L).coerceAtLeast(0L),
                bestResolution = bestRes,
                isHdr = o.optBoolean("is_hdr", false),
            )
        }

        fun parse(json: String): SbCatalogTitle {
            val o = try {
                JSONObject(json)
            } catch (e: Exception) {
                throw MvException(
                    """{"domain":"mv","code":"E_JSON","kind":"runtime","detail":${escapeJsonString("Malformed SbCatalogTitle JSON: ${e.message}")},"retriable":false}"""
                )
            }
            return fromJsonObject(o)
        }

        fun parseList(json: String): List<SbCatalogTitle> {
            val arr = try {
                JSONArray(json)
            } catch (e: Exception) {
                throw MvException(
                    """{"domain":"mv","code":"E_JSON","kind":"runtime","detail":${escapeJsonString("Malformed SbCatalogTitle list JSON: ${e.message}")},"retriable":false}"""
                )
            }
            return buildList {
                for (i in 0 until arr.length()) {
                    arr.optJSONObject(i)?.let { add(fromJsonObject(it)) }
                }
            }
        }
    }
}

/**
 * Paged DTO for `CatalogTitlePageDto` in `crates/mv-android/src/types.rs` (Audit §6.3 & §6.4).
 */
data class SbCatalogTitlePage(
    val rows: List<SbCatalogTitle>,
    val skip: Int,
    val hasMore: Boolean,
    val totalMatching: Int,
) {
    companion object {
        fun parse(json: String): SbCatalogTitlePage {
            val o = try {
                JSONObject(json)
            } catch (e: Exception) {
                throw MvException(
                    """{"domain":"mv","code":"E_JSON","kind":"runtime","detail":${escapeJsonString("Malformed SbCatalogTitlePage JSON: ${e.message}")},"retriable":false}"""
                )
            }
            val arr = o.optJSONArray("rows") ?: JSONArray()
            val rows = buildList {
                for (i in 0 until arr.length()) {
                    arr.optJSONObject(i)?.let { add(SbCatalogTitle.fromJsonObject(it)) }
                }
            }
            return SbCatalogTitlePage(
                rows = rows,
                skip = o.optInt("skip", 0).coerceAtLeast(0),
                hasMore = o.optBoolean("has_more", false),
                totalMatching = o.optInt("total_matching", rows.size).coerceAtLeast(0),
            )
        }
    }
}

/**
 * Shared DTO for `JobGroupSummaryDto` in `crates/mv-android/src/types.rs` (Audit §5.4 / 30.8).
 * Distinguishes replica-upload rows (`totalRows`/`verifiedRows`) from distinct media objects
 * (`distinctObjectCount`/`verifiedObjectCount`).
 */
data class MvJobGroupSummary(
    val releaseId: String,
    val title: String,
    val releaseStatus: String,
    val totalRows: Int,
    val verifiedRows: Int,
    val runningRows: Int,
    val failedRows: Int,
    val pendingRows: Int,
    val distinctObjectCount: Int = 0,
    val verifiedObjectCount: Int = 0,
    val lastError: String?,
    val updatedAt: String?,
) {
    companion object {
        fun parseList(json: String): List<MvJobGroupSummary> {
            val arr = try {
                JSONArray(json)
            } catch (e: Exception) {
                throw MvException(
                    """{"domain":"mv","code":"E_JSON","kind":"runtime","detail":${escapeJsonString("Malformed MvJobGroupSummary list JSON: ${e.message}")},"retriable":false}"""
                )
            }
            return buildList {
                for (i in 0 until arr.length()) {
                    val o = arr.optJSONObject(i) ?: continue
                    val rid = o.optString("release_id")
                    add(
                        MvJobGroupSummary(
                            releaseId = rid,
                            title = if (o.isNull("title")) rid else o.optString("title").ifBlank { rid },
                            releaseStatus = if (o.isNull("release_status")) "" else o.optString("release_status"),
                            totalRows = o.optInt("total_rows", 0).coerceAtLeast(0),
                            verifiedRows = o.optInt("verified_rows", 0).coerceAtLeast(0),
                            runningRows = o.optInt("running_rows", 0).coerceAtLeast(0),
                            failedRows = o.optInt("failed_rows", 0).coerceAtLeast(0),
                            pendingRows = o.optInt("pending_rows", 0).coerceAtLeast(0),
                            distinctObjectCount = o.optInt("distinct_object_count", 0).coerceAtLeast(0),
                            verifiedObjectCount = o.optInt("verified_object_count", 0).coerceAtLeast(0),
                            lastError = if (!o.has("last_error") || o.isNull("last_error")) null else o.optString("last_error").takeIf { it.isNotBlank() && it != "null" },
                            updatedAt = if (!o.has("updated_at") || o.isNull("updated_at")) null else o.optString("updated_at").takeIf { it.isNotBlank() && it != "null" },
                        )
                    )
                }
            }
        }
    }
}

/**
 * Shared DTO for `TitleGroupRowDto` / `TitleGroupPageDto` (30.8 audit).
 * Represents one complete logical title group aggregated in Rust across ALL editions.
 */
data class MvTitleGroup(
    val titleId: String,
    val primaryTitle: String,
    val kind: String,
    val year: Int?,
    val editionCount: Int,
    val activeCount: Int,
    val publishingCount: Int,
    val failedCount: Int,
    val stagedCount: Int,
    val withdrawnCount: Int,
    val latestStatus: String,
    val lastPublishedAt: String?,
    val verifiedReplicaCount: Int,
    val requiredReplicaCount: Int,
    val totalSize: Long,
    val lastError: String?,
) {
    companion object {
        fun fromJsonObject(o: JSONObject): MvTitleGroup {
            val tid = o.optString("title_id")
            fun optClean(k: String): String? =
                if (!o.has(k) || o.isNull(k)) null else o.optString(k).takeIf { it.isNotBlank() && it != "null" }
            return MvTitleGroup(
                titleId = tid,
                primaryTitle = optClean("primary_title") ?: tid,
                kind = optClean("kind") ?: "movie",
                year = if (!o.has("year") || o.isNull("year")) null else o.optInt("year", 0).takeIf { it > 0 },
                editionCount = o.optInt("edition_count", 0).coerceAtLeast(0),
                activeCount = o.optInt("active_count", 0).coerceAtLeast(0),
                publishingCount = o.optInt("publishing_count", 0).coerceAtLeast(0),
                failedCount = o.optInt("failed_count", 0).coerceAtLeast(0),
                stagedCount = o.optInt("staged_count", 0).coerceAtLeast(0),
                withdrawnCount = o.optInt("withdrawn_count", 0).coerceAtLeast(0),
                latestStatus = optClean("latest_status") ?: "staged",
                lastPublishedAt = optClean("last_published_at"),
                verifiedReplicaCount = o.optInt("verified_replica_count", 0).coerceAtLeast(0),
                requiredReplicaCount = o.optInt("required_replica_count", 0).coerceAtLeast(0),
                totalSize = o.optLong("total_size", 0L).coerceAtLeast(0L),
                lastError = optClean("last_error"),
            )
        }
    }
}

data class MvTitleGroupPage(
    val rows: List<MvTitleGroup>,
    val skip: Int,
    val hasMore: Boolean,
    val totalMatching: Int,
    val publishingGroups: Int = 0,
    val failedGroups: Int = 0,
    val stagedGroups: Int = 0,
    val activeGroups: Int = 0,
    val withdrawnGroups: Int = 0,
) {
    companion object {
        fun parse(json: String): MvTitleGroupPage {
            val o = try {
                JSONObject(json)
            } catch (e: Exception) {
                throw MvException(
                    """{"domain":"mv","code":"E_JSON","kind":"runtime","detail":${escapeJsonString("Malformed MvTitleGroupPage JSON: ${e.message}")},"retriable":false}"""
                )
            }
            val arr = o.optJSONArray("rows") ?: JSONArray()
            val rows = buildList {
                for (i in 0 until arr.length()) {
                    arr.optJSONObject(i)?.let { add(MvTitleGroup.fromJsonObject(it)) }
                }
            }
            return MvTitleGroupPage(
                rows = rows,
                skip = o.optInt("skip", 0).coerceAtLeast(0),
                hasMore = o.optBoolean("has_more", false),
                totalMatching = o.optInt("total_matching", rows.size).coerceAtLeast(0),
                publishingGroups = o.optInt("publishing_groups", 0).coerceAtLeast(0),
                failedGroups = o.optInt("failed_groups", 0).coerceAtLeast(0),
                stagedGroups = o.optInt("staged_groups", 0).coerceAtLeast(0),
                activeGroups = o.optInt("active_groups", 0).coerceAtLeast(0),
                withdrawnGroups = o.optInt("withdrawn_groups", 0).coerceAtLeast(0),
            )
        }
    }
}

/**
 * Shared DTO for lazy-loaded edition rows (`TitleEditionDto` / `TitleEditionPageDto`).
 */
data class MvTitleEdition(
    val releaseId: String,
    val titleId: String,
    val label: String?,
    val originalFilename: String?,
    val resolution: String?,
    val codec: String?,
    val hdr: String?,
    val container: String?,
    val fileSize: Long,
    val status: String,
    val verifiedReplicaCount: Int,
    val requiredReplicaCount: Int,
    val lastError: String?,
    val publishedAt: String?,
    val manifestHash: String?,
    val recordCount: Long,
    val distinctObjectCount: Int,
) {
    companion object {
        fun fromJsonObject(o: JSONObject): MvTitleEdition {
            fun optClean(k: String): String? =
                if (!o.has(k) || o.isNull(k)) null else o.optString(k).takeIf { it.isNotBlank() && it != "null" }
            return MvTitleEdition(
                releaseId = o.optString("release_id"),
                titleId = o.optString("title_id"),
                label = optClean("label"),
                originalFilename = optClean("original_filename"),
                resolution = optClean("resolution"),
                codec = optClean("codec"),
                hdr = optClean("hdr"),
                container = optClean("container"),
                fileSize = o.optLong("file_size", 0L).coerceAtLeast(0L),
                status = optClean("status") ?: "staged",
                verifiedReplicaCount = o.optInt("verified_replica_count", 0).coerceAtLeast(0),
                requiredReplicaCount = o.optInt("required_replica_count", 0).coerceAtLeast(0),
                lastError = optClean("last_error"),
                publishedAt = optClean("published_at"),
                manifestHash = optClean("manifest_hash"),
                recordCount = o.optLong("record_count", 0L).coerceAtLeast(0L),
                distinctObjectCount = o.optInt("distinct_object_count", 0).coerceAtLeast(0),
            )
        }
    }
}

data class MvTitleEditionPage(
    val titleId: String,
    val rows: List<MvTitleEdition>,
    val skip: Int,
    val hasMore: Boolean,
    val totalMatching: Int,
) {
    companion object {
        fun parse(json: String): MvTitleEditionPage {
            val o = try {
                JSONObject(json)
            } catch (e: Exception) {
                throw MvException(
                    """{"domain":"mv","code":"E_JSON","kind":"runtime","detail":${escapeJsonString("Malformed MvTitleEditionPage JSON: ${e.message}")},"retriable":false}"""
                )
            }
            val arr = o.optJSONArray("rows") ?: JSONArray()
            val rows = buildList {
                for (i in 0 until arr.length()) {
                    arr.optJSONObject(i)?.let { add(MvTitleEdition.fromJsonObject(it)) }
                }
            }
            return MvTitleEditionPage(
                titleId = o.optString("title_id"),
                rows = rows,
                skip = o.optInt("skip", 0).coerceAtLeast(0),
                hasMore = o.optBoolean("has_more", false),
                totalMatching = o.optInt("total_matching", rows.size).coerceAtLeast(0),
            )
        }
    }
}

package org.mediavault.consumer

import android.content.SharedPreferences
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.MvException
import org.mediavault.shared.ffi

private const val PAGE_SIZE = 100L
private const val KEY_SYNC_REPORT_JSON = "last_sync_report_json"
private const val KEY_SYNC_AT_MS = "last_sync_at_ms"

data class DiscoverUiState(
    val publishers: List<JSONObject> = emptyList(),
    val syncReport: JSONObject? = null,
    val lastSyncAtMs: Long = 0L,
    val loading: Boolean = false,
    val syncing: Boolean = false,
    val phaseLabel: String = "",
    val statusMessage: String? = null,
    val error: MvException? = null,
)

/**
 * Owns publisher management & discovery sync lifecycle (P1.9, P2.4, P2.12).
 * Sync failures preserve existing publisher rows and isolate failed publishers.
 */
class DiscoverViewModel : ViewModel() {
    private val _uiState = MutableStateFlow(DiscoverUiState())
    val uiState: StateFlow<DiscoverUiState> = _uiState.asStateFlow()

    fun hydrateSyncReport(prefs: SharedPreferences) {
        val raw = prefs.getString(KEY_SYNC_REPORT_JSON, null)
        val at = prefs.getLong(KEY_SYNC_AT_MS, 0L)
        if (!raw.isNullOrBlank()) {
            val rep = runCatching { JSONObject(raw) }.getOrNull()
            if (rep != null) {
                _uiState.update { it.copy(syncReport = rep, lastSyncAtMs = at) }
            }
        }
    }

    fun refreshPublishers(core: SbAndroidCore) {
        viewModelScope.launch(Dispatchers.IO) {
            _uiState.update { it.copy(loading = true) }
            try {
                refreshPublishersInline(core)
            } catch (e: MvException) {
                _uiState.update { it.copy(loading = false, error = e) }
            }
        }
    }

    fun setStatusBanner(message: String?) {
        _uiState.update { it.copy(statusMessage = message) }
    }

    fun clearError() {
        _uiState.update { it.copy(error = null) }
    }

    /**
     * Follow-up audit §2: global discovery is owned by [DiscoveryCoordinator]
     * (single-flight, incremental). This ViewModel only refreshes the
     * publisher list when the coordinator signals completion.
     */
    fun checkNow(core: SbAndroidCore, prefs: SharedPreferences) {
        DiscoveryCoordinator.checkNow(core, prefs)
    }

    /** Awaitable publisher refresh used by per-publisher sync (audit §8.2). */
    private suspend fun refreshPublishersInline(core: SbAndroidCore) {
        val arr = JSONArray(ffi { core.publisherList() })
        val parsed = (0 until arr.length()).map { arr.getJSONObject(it) }
        _uiState.update { it.copy(publishers = parsed, loading = false, error = null) }
    }

    fun verifyPublisher(core: SbAndroidCore, publisherId: String) {
        if (_uiState.value.syncing) return
        viewModelScope.launch(Dispatchers.IO) {
            _uiState.update {
                it.copy(syncing = true, phaseLabel = "Verifying signature for $publisherId…", error = null)
            }
            try {
                ffi { core.publisherVerify(publisherId) }
                val arr = JSONArray(ffi { core.publisherList() })
                val parsed = (0 until arr.length()).map { arr.getJSONObject(it) }
                _uiState.update {
                    it.copy(
                        syncing = false,
                        phaseLabel = "",
                        publishers = parsed,
                        statusMessage = "Cryptographic signature verified for $publisherId.",
                    )
                }
            } catch (e: MvException) {
                _uiState.update { it.copy(syncing = false, phaseLabel = "", error = e) }
            }
        }
    }

    fun removePublisher(core: SbAndroidCore, publisherId: String) {
        viewModelScope.launch(Dispatchers.IO) {
            _uiState.update { it.copy(syncing = true, phaseLabel = "Removing $publisherId…", error = null) }
            try {
                ffi { core.publisherRemove(publisherId) }
                val arr = JSONArray(ffi { core.publisherList() })
                val parsed = (0 until arr.length()).map { arr.getJSONObject(it) }
                _uiState.update {
                    it.copy(
                        syncing = false,
                        phaseLabel = "",
                        publishers = parsed,
                        statusMessage = "Removed $publisherId from this device.",
                    )
                }
            } catch (e: MvException) {
                _uiState.update { it.copy(syncing = false, phaseLabel = "", error = e) }
            }
        }
    }

    /** §7.2 / audit §8.2: per-publisher sync that AWAITS the publisher-list
     * refresh and notifies the shared catalog state (Library) BEFORE
     * announcing completion. */
    fun syncPublisher(core: SbAndroidCore, publisherId: String) {
        if (_uiState.value.syncing || DiscoveryCoordinator.state.value.active) return
        viewModelScope.launch(Dispatchers.IO) {
            _uiState.update {
                it.copy(syncing = true, phaseLabel = "Syncing $publisherId…", error = null)
            }
            try {
                ffi { core.syncPublisher(publisherId) }
                refreshPublishersInline(core)
                DiscoveryCoordinator.notifyDataChanged(publishersChanged = true)
                _uiState.update {
                    it.copy(
                        syncing = false,
                        phaseLabel = "",
                        statusMessage = "Synced $publisherId — publisher list and catalog refreshed.",
                    )
                }
            } catch (e: MvException) {
                _uiState.update { it.copy(syncing = false, phaseLabel = "", error = e) }
            }
        }
    }
}

enum class SbLibrarySort(val label: String) {
    TITLE("Title"),
    YEAR("Year"),
    QUALITY("Quality"),
    SIZE("Size"),
    PUBLISHER("Publishers"),
}

internal fun resolutionRank(resolution: String?): Int {
    val r = resolution?.lowercase().orEmpty()
    return when {
        "4320" in r || "8k" in r -> 80
        "2160" in r || "4k" in r || "uhd" in r -> 70
        "1440" in r || "2k" in r -> 60
        "1080" in r || "fhd" in r -> 50
        "720" in r || "hd" in r -> 40
        "576" in r -> 30
        "480" in r || "sd" in r -> 20
        "360" in r -> 10
        else -> 0
    }
}

internal fun appendTitlesPage(
    existing: List<org.mediavault.shared.SbCatalogTitle>,
    incoming: List<org.mediavault.shared.SbCatalogTitle>,
): List<org.mediavault.shared.SbCatalogTitle> {
    if (existing.isEmpty()) return incoming.distinctBy { it.titleId }
    val seen = existing.mapTo(HashSet()) { it.titleId }
    val out = ArrayList<org.mediavault.shared.SbCatalogTitle>(existing.size + incoming.size)
    out.addAll(existing)
    for (item in incoming) {
        if (seen.add(item.titleId)) out.add(item)
    }
    return out
}

/** audit §4.2: map the UI sort to the Rust server-side ORDER BY key. */
internal fun sortWire(sort: SbLibrarySort): String = when (sort) {
    SbLibrarySort.TITLE -> "title"
    SbLibrarySort.YEAR -> "year"
    SbLibrarySort.QUALITY -> "quality"
    SbLibrarySort.SIZE -> "size"
    SbLibrarySort.PUBLISHER -> "publisher"
}

internal fun sortCatalogTitles(
    titles: List<org.mediavault.shared.SbCatalogTitle>,
    sort: SbLibrarySort,
): List<org.mediavault.shared.SbCatalogTitle> = when (sort) {
    SbLibrarySort.TITLE -> titles.sortedWith(compareBy(String.CASE_INSENSITIVE_ORDER) { it.primaryTitle })
    SbLibrarySort.YEAR -> titles.sortedWith(
        compareByDescending<org.mediavault.shared.SbCatalogTitle> { it.year ?: 0 }
            .thenBy(String.CASE_INSENSITIVE_ORDER) { it.primaryTitle },
    )
    SbLibrarySort.QUALITY -> titles.sortedWith(
        compareByDescending<org.mediavault.shared.SbCatalogTitle> { resolutionRank(it.bestResolution) }
            .thenByDescending { it.isHdr }
            .thenBy(String.CASE_INSENSITIVE_ORDER) { it.primaryTitle },
    )
    SbLibrarySort.SIZE -> titles.sortedWith(
        compareByDescending<org.mediavault.shared.SbCatalogTitle> { it.totalSize }
            .thenBy(String.CASE_INSENSITIVE_ORDER) { it.primaryTitle },
    )
    SbLibrarySort.PUBLISHER -> titles.sortedWith(
        compareByDescending<org.mediavault.shared.SbCatalogTitle> { it.publisherCount }
            .thenBy(String.CASE_INSENSITIVE_ORDER) { it.primaryTitle },
    )
}

private data class PendingReload(
    val core: SbAndroidCore,
    val append: Boolean,
    val kind: String,
    val sort: SbLibrarySort,
    val query: String,
    val skip: Long,
    val gen: Long,
)

private const val RELOAD_DEBOUNCE_MS = 180L

data class SbLibraryUiState(
    val kind: String = "movie",
    /** Follow-up2 audit §5 P1.1: one entry per logical TITLE. */
    val titles: List<org.mediavault.shared.SbCatalogTitle> = emptyList(),
    val skip: Long = 0L,
    val hasMore: Boolean = false,
    val totalMatching: Int = 0,
    val sort: SbLibrarySort = SbLibrarySort.TITLE,
    val searchOpen: Boolean = false,
    val searchQuery: String = "",
    val searchTooShort: Boolean = false,
    val loading: Boolean = true,
    val syncingUpdates: Boolean = false,
    val publisherCount: Int = 0,
    val lastCheckedAtMs: Long = 0L,
    val showingStaleCacheWarning: Boolean = false,
    val error: MvException? = null,
)

/**
 * Explicitly separates local SQL library loading (`Reload local`) from network discovery sync
 * (`Check for updates` -> `core.discoverNow()`) per P1.9.
 */
class SbLibraryViewModel : ViewModel() {
    private val _uiState = MutableStateFlow(SbLibraryUiState())
    val uiState: StateFlow<SbLibraryUiState> = _uiState.asStateFlow()

    fun setKind(core: SbAndroidCore, kind: String) {
        _uiState.update {
            it.copy(kind = kind, searchOpen = false, searchQuery = "", searchTooShort = false, skip = 0L, error = null)
        }
        reloadLocal(core, append = false, debounceMs = RELOAD_DEBOUNCE_MS)
    }

    fun setSort(core: SbAndroidCore, sort: SbLibrarySort) {
        // audit §4.2: the sort must be applied by RUST before pagination — a
        // Kotlin-side sort of the loaded subset cannot be globally correct.
        // Keep the local re-sort as an instant preview; the reload re-queries
        // with the sort parameter for the authoritative global order.
        _uiState.update { it.copy(sort = sort, titles = sortCatalogTitles(it.titles, sort)) }
        reloadLocal(core, append = false, debounceMs = RELOAD_DEBOUNCE_MS)
    }

    fun toggleSearch(core: SbAndroidCore) {
        val current = _uiState.value
        if (current.searchOpen && current.searchQuery.isNotEmpty()) {
            _uiState.update { it.copy(searchQuery = "", searchTooShort = false) }
            reloadLocal(core, append = false)
        } else {
            val nextOpen = !current.searchOpen
            _uiState.update {
                it.copy(
                    searchOpen = nextOpen,
                    searchQuery = if (!nextOpen) "" else it.searchQuery,
                    searchTooShort = false,
                )
            }
            if (!nextOpen) reloadLocal(core, append = false)
        }
    }

    fun updateSearchQuery(q: String) {
        val trimmed = q.trim()
        val tooShort = trimmed.length == 1
        _uiState.update {
            it.copy(
                searchQuery = q,
                searchTooShort = tooShort,
                titles = if (tooShort) emptyList() else it.titles,
                hasMore = if (tooShort) false else it.hasMore,
                totalMatching = if (tooShort) 0 else it.totalMatching,
            )
        }
    }

    fun refreshMetadataCounts(core: SbAndroidCore, prefs: SharedPreferences) {
        val lastAt = prefs.getLong(KEY_SYNC_AT_MS, 0L)
        viewModelScope.launch(Dispatchers.IO) {
            val pubs = runCatching { JSONArray(ffi { core.publisherList() }).length() }.getOrDefault(0)
            _uiState.update { it.copy(publisherCount = pubs, lastCheckedAtMs = lastAt) }
        }
    }

    private var reloadGen = 0L
    private var debounceJob: kotlinx.coroutines.Job? = null
    private var reloadInFlight = false
    private var pendingReload: PendingReload? = null

    /**
     * 30.4 / 30.7 audit: uses `catalogTitlesPage(kind, skip, query, sort)` for BOTH browse
     * and kind-aware search so poster URLs, HDR, episode/release/publisher counts, and
     * pagination metadata are authoritative from Rust.
     *
     * Because synchronous JNI/SQLite calls cannot be interrupted mid-flight, requests are
     * optionally debounced and strictly serialized: at most one native call runs at a time,
     * and superseded requests coalesce into a single [pendingReload] containing only the
     * latest parameters.
     */
    fun reloadLocal(
        core: SbAndroidCore,
        append: Boolean = false,
        debounceMs: Long = 0L,
    ) {
        val snap = _uiState.value
        val q = if (snap.searchOpen) snap.searchQuery.trim() else ""
        if (snap.searchOpen && q.length == 1) {
            debounceJob?.cancel()
            pendingReload = null
            ++reloadGen
            _uiState.update {
                it.copy(titles = emptyList(), skip = 0L, hasMore = false, totalMatching = 0, loading = false, searchTooShort = true)
            }
            return
        }
        val req = PendingReload(
            core = core,
            append = append,
            kind = snap.kind,
            sort = snap.sort,
            query = q,
            skip = if (append) snap.titles.size.toLong() else 0L,
            gen = ++reloadGen,
        )
        debounceJob?.cancel()
        if (debounceMs > 0L && !append) {
            _uiState.update { it.copy(loading = true, searchTooShort = false, error = null) }
            debounceJob = viewModelScope.launch(Dispatchers.Main.immediate) {
                kotlinx.coroutines.delay(debounceMs)
                enqueueReload(req)
            }
        } else {
            enqueueReload(req)
        }
    }

    private fun enqueueReload(req: PendingReload) {
        pendingReload = req
        if (reloadInFlight) {
            _uiState.update { it.copy(loading = true, searchTooShort = false, error = null) }
            return
        }
        reloadInFlight = true
        drainReloadQueue()
    }

    private fun drainReloadQueue() {
        viewModelScope.launch(Dispatchers.Main.immediate) {
            try {
                while (pendingReload != null) {
                    val next = pendingReload ?: break
                    pendingReload = null
                    reloadInFlight = true
                    _uiState.update { it.copy(loading = true, searchTooShort = false, error = null) }
                    try {
                        val page = kotlinx.coroutines.withContext(Dispatchers.IO) {
                            ffi {
                                next.core.catalogTitlesPage(next.kind, next.skip, next.query, sortWire(next.sort))
                            }
                        }
                        if (next.gen == reloadGen) {
                            _uiState.update { cur ->
                                val merged = if (next.append) appendTitlesPage(cur.titles, page.rows) else page.rows
                                cur.copy(
                                    titles = merged,
                                    skip = (next.skip + page.rows.size.toLong()),
                                    hasMore = page.hasMore,
                                    totalMatching = page.totalMatching,
                                    loading = false,
                                    kind = next.kind,
                                )
                            }
                        }
                    } catch (e: MvException) {
                        if (next.gen == reloadGen) {
                            _uiState.update { it.copy(loading = false, error = e) }
                        }
                    }
                }
            } finally {
                reloadInFlight = false
            }
        }
    }

    /**
     * Follow-up audit §2: the global operation is owned by
     * [DiscoveryCoordinator]; incremental catalog arrivals are observed via
     * `DiscoveryCoordinator.state.catalogRevision` (see LibraryScreen).
     */
    fun checkForUpdates(core: SbAndroidCore, prefs: SharedPreferences) {
        DiscoveryCoordinator.checkNow(core, prefs)
    }
}

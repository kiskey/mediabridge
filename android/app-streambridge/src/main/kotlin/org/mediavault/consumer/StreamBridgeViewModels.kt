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
}

data class SbLibraryUiState(
    val kind: String = "movie",
    /** Follow-up2 audit §5 P1.1: one entry per logical TITLE. */
    val titles: List<org.mediavault.shared.SbCatalogTitle> = emptyList(),
    val skip: Long = 0L,
    val hasMore: Boolean = false,
    val searchOpen: Boolean = false,
    val searchQuery: String = "",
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
        _uiState.update { it.copy(kind = kind, searchOpen = false, searchQuery = "", error = null) }
        reloadLocal(core, append = false)
    }

    fun toggleSearch(core: SbAndroidCore) {
        val current = _uiState.value
        if (current.searchOpen && current.searchQuery.isNotEmpty()) {
            _uiState.update { it.copy(searchQuery = "") }
            reloadLocal(core, append = false)
        } else {
            val nextOpen = !current.searchOpen
            _uiState.update { it.copy(searchOpen = nextOpen, searchQuery = if (!nextOpen) "" else it.searchQuery) }
            if (!nextOpen) reloadLocal(core, append = false)
        }
    }

    fun updateSearchQuery(q: String) {
        _uiState.update { it.copy(searchQuery = q) }
    }

    fun refreshMetadataCounts(core: SbAndroidCore, prefs: SharedPreferences) {
        val lastAt = prefs.getLong(KEY_SYNC_AT_MS, 0L)
        viewModelScope.launch(Dispatchers.IO) {
            val pubs = runCatching { JSONArray(ffi { core.publisherList() }).length() }.getOrDefault(0)
            _uiState.update { it.copy(publisherCount = pubs, lastCheckedAtMs = lastAt) }
        }
    }

    // Follow-up2 audit P2.4: monotonic request generation — a slow reload
    // whose query/kind no longer matches is DISCARDED, never applied.
    private var reloadGen = 0L

    /**
     * Follow-up2 audit §5 P1.1/P1.5: loads TITLE-level rows via
     * `catalogTitles` (deterministic order + tie-breaker). Search results
     * (release rows from FTS) are de-duplicated per title in the ViewModel so
     * a series/quality never renders as repeated tiles.
     */
    fun reloadLocal(core: SbAndroidCore, append: Boolean = false) {
        val snap = _uiState.value
        val q = snap.searchQuery.trim()
        val kindAtRequest = snap.kind
        val searchAtRequest = snap.searchOpen
        val gen = ++reloadGen
        viewModelScope.launch(Dispatchers.IO) {
            _uiState.update { it.copy(loading = true, error = null) }
            try {
                val titles: List<org.mediavault.shared.SbCatalogTitle> =
                    if (searchAtRequest && q.length >= 2) {
                        val arr = JSONArray(ffi { core.catalogSearch(q) })
                        val seen = LinkedHashSet<String>()
                        (0 until arr.length()).mapNotNull { i ->
                            val o = arr.getJSONObject(i)
                            val tid = o.optString("title_id")
                            if (!seen.add(tid)) return@mapNotNull null
                            org.mediavault.shared.SbCatalogTitle(
                                titleId = tid,
                                kind = o.optString("kind", "movie"),
                                primaryTitle = o.optString("primary_title").ifBlank { tid },
                                year = o.optInt("year", 0).takeIf { it > 0 },
                                posterUrl = null,
                                releaseCount = 1L,
                                publisherCount = 1L,
                                episodeCount = 0L,
                                totalSize = o.optLong("size", 0L),
                                bestResolution = o.optString("resolution").takeIf { it.isNotBlank() },
                                isHdr = false,
                            )
                        }
                    } else {
                        val targetSkip = if (append) snap.skip else 0L
                        ffi { core.catalogTitles(kindAtRequest, targetSkip) }
                    }
                // Audit P2.4: apply only if this is still the newest request.
                if (gen == reloadGen) {
                    _uiState.update {
                        it.copy(
                            titles = titles,
                            skip = if (append) snap.skip + titles.size.toLong() else titles.size.toLong(),
                            hasMore = titles.size.toLong() >= PAGE_SIZE,
                            loading = false,
                            kind = kindAtRequest,
                        )
                    }
                }
            } catch (e: MvException) {
                if (gen == reloadGen) {
                    _uiState.update { it.copy(loading = false, error = e) }
                }
            }
        }
    }

    /**
     * Follow-up audit §2: the global operation is owned by
     * [DiscoveryCoordinator]; incremental catalog arrivals are observed via
     * `DiscoveryCoordinator.state.catalogRevision` (see LibraryScreen), so
     * this no longer performs an end-of-run-only refresh.
     */
    fun checkForUpdates(core: SbAndroidCore, prefs: SharedPreferences) {
        DiscoveryCoordinator.checkNow(core, prefs)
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

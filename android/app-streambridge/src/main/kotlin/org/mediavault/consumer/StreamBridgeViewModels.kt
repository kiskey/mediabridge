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
                val arr = JSONArray(ffi { core.publisherList() })
                val parsed = (0 until arr.length()).map { arr.getJSONObject(it) }
                _uiState.update { it.copy(publishers = parsed, loading = false, error = null) }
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

    fun checkNow(core: SbAndroidCore, prefs: SharedPreferences) {
        if (_uiState.value.syncing) return
        viewModelScope.launch(Dispatchers.IO) {
            _uiState.update {
                it.copy(
                    syncing = true,
                    phaseLabel = "Checking directory & Nostr announcements…",
                    error = null,
                    statusMessage = null,
                )
            }
            try {
                val rep = JSONObject(ffi { core.discoverNow() })
                val now = System.currentTimeMillis()
                prefs.edit()
                    .putString(KEY_SYNC_REPORT_JSON, rep.toString())
                    .putLong(KEY_SYNC_AT_MS, now)
                    .apply()
                val arr = JSONArray(ffi { core.publisherList() })
                val parsed = (0 until arr.length()).map { arr.getJSONObject(it) }
                _uiState.update {
                    it.copy(
                        syncing = false,
                        phaseLabel = "",
                        syncReport = rep,
                        lastSyncAtMs = now,
                        publishers = parsed,
                    )
                }
            } catch (e: MvException) {
                _uiState.update {
                    it.copy(
                        syncing = false,
                        phaseLabel = "",
                        error = e,
                    )
                }
            }
        }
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
    val rows: List<JSONObject> = emptyList(),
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

    fun reloadLocal(core: SbAndroidCore, append: Boolean = false) {
        val snap = _uiState.value
        val q = snap.searchQuery.trim()
        viewModelScope.launch(Dispatchers.IO) {
            _uiState.update { it.copy(loading = true, error = null) }
            try {
                if (snap.searchOpen && q.length >= 2) {
                    val arr = JSONArray(ffi { core.catalogSearch(q) })
                    val results = (0 until arr.length()).map { arr.getJSONObject(it) }
                    _uiState.update {
                        it.copy(rows = results, skip = 0L, hasMore = false, loading = false)
                    }
                } else {
                    val targetSkip = if (append) snap.skip + PAGE_SIZE else 0L
                    val arr = JSONArray(ffi { core.catalogList(snap.kind, targetSkip) })
                    val page = (0 until arr.length()).map { arr.getJSONObject(it) }
                    // Review 3.0 §10.4: publisher counts are refreshed only by
                    // import/remove/discovery — NOT on every local page or search.
                    _uiState.update {
                        it.copy(
                            rows = if (append) it.rows + page else page,
                            skip = targetSkip,
                            hasMore = page.size.toLong() >= PAGE_SIZE,
                            loading = false,
                        )
                    }
                }
            } catch (e: MvException) {
                _uiState.update { it.copy(loading = false, error = e) }
            }
        }
    }

    fun checkForUpdates(core: SbAndroidCore, prefs: SharedPreferences) {
        if (_uiState.value.syncingUpdates) return
        // Review 3.0 §10.4: a SINGLE coroutine owns check-for-updates and
        // AWAITS the post-sync catalog refresh before completing — the old
        // version launched reloadLocal() as a separate coroutine and could
        // mark syncing complete before the refresh finished.
        viewModelScope.launch(Dispatchers.IO) {
            _uiState.update { it.copy(syncingUpdates = true, error = null, showingStaleCacheWarning = false) }
            try {
                val rep = JSONObject(ffi { core.discoverNow() })
                val now = System.currentTimeMillis()
                prefs.edit()
                    .putString(KEY_SYNC_REPORT_JSON, rep.toString())
                    .putLong(KEY_SYNC_AT_MS, now)
                    .apply()
                // In-place local refresh (no separate coroutine).
                val snap = _uiState.value
                val q = snap.searchQuery.trim()
                val arr = if (snap.searchOpen && q.length >= 2) {
                    JSONArray(ffi { core.catalogSearch(q) })
                } else {
                    JSONArray(ffi { core.catalogList(snap.kind, 0L) })
                }
                val rows = (0 until arr.length()).map { arr.getJSONObject(it) }
                val pubs = runCatching { JSONArray(ffi { core.publisherList() }).length() }
                    .getOrDefault(snap.publisherCount)
                _uiState.update {
                    it.copy(
                        lastCheckedAtMs = now,
                        syncingUpdates = false,
                        rows = rows,
                        skip = 0L,
                        hasMore = rows.size.toLong() >= PAGE_SIZE,
                        publisherCount = pubs,
                    )
                }
            } catch (e: MvException) {
                _uiState.update {
                    it.copy(
                        syncingUpdates = false,
                        showingStaleCacheWarning = it.rows.isNotEmpty(),
                        error = e,
                    )
                }
            }
        }
    }

    /** §7.2: per-publisher sync (`sync --publisher` parity). */
    fun syncPublisher(core: SbAndroidCore, publisherId: String) {
        if (_uiState.value.syncing) return
        viewModelScope.launch(Dispatchers.IO) {
            _uiState.update {
                it.copy(syncing = true, phaseLabel = "Syncing $publisherId…", error = null)
            }
            try {
                ffi { core.syncPublisher(publisherId) }
                refreshPublishers(core)
                _uiState.update {
                    it.copy(
                        syncing = false,
                        phaseLabel = "",
                        statusMessage = "Synced $publisherId — catalog updated.",
                    )
                }
            } catch (e: MvException) {
                _uiState.update { it.copy(syncing = false, phaseLabel = "", error = e) }
            }
        }
    }
}

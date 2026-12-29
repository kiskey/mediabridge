package org.mediavault.publisher

import android.content.Context
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.core.MvAndroidCore
import org.mediavault.shared.MvException
import org.mediavault.shared.ffi
import java.util.Locale

data class MvLibraryUiState(
    /** Follow-up2 audit §6 P1.1: PAGED rows — the full library is no longer
     *  held in memory. Filtering/search are computed in the ViewModel. */
    val releases: List<JSONObject> = emptyList(),
    val status: JSONObject? = null,
    val loading: Boolean = true,
    val loadingMore: Boolean = false,
    val hasMore: Boolean = false,
    val totalMatching: Int = 0,
    val busy: Boolean = false,
    val filter: String = "All",
    val query: String = "",
    val hasIdentity: Boolean = false,
    val hasTelegram: Boolean = false,
    val hasMetadataChannel: Boolean = false,
    val hasStorageChannel: Boolean = false,
    val hasConfirmedChannel: Boolean = false,
    val infoLine: String? = null,
    val error: MvException? = null,
)

internal fun statusFilterForLabel(filter: String): String = when (filter) {
    "Draft / Staged" -> "staged"
    "Publishing" -> "publishing"
    "Published" -> "active"
    "Needs attention" -> "failed"
    "Withdrawn" -> "withdrawn"
    else -> ""
}

internal fun shouldApplyPageResult(
    expectedGen: Long,
    currentGen: Long,
    expectedKey: String,
    currentKey: String,
): Boolean = expectedGen == currentGen && expectedKey == currentKey

class MvLibraryViewModel(private val core: MvAndroidCore) : ViewModel() {
    private val _state = MutableStateFlow(MvLibraryUiState())
    val state: StateFlow<MvLibraryUiState> = _state.asStateFlow()

    private var searchJob: kotlinx.coroutines.Job? = null
    private var refreshJob: kotlinx.coroutines.Job? = null
    private var loadMoreJob: kotlinx.coroutines.Job? = null
    private var requestGen: Long = 0L

    private fun currentRequestKey(snap: MvLibraryUiState = _state.value): String =
        "${snap.filter}|${snap.query.trim()}"

    init {
        refresh()
    }

    fun setFilter(filter: String) {
        if (_state.value.filter == filter) return
        searchJob?.cancel()
        loadMoreJob?.cancel()
        _state.update { it.copy(filter = filter, loadingMore = false) }
        refresh()
    }

    /** Follow-up2 audit §6 P1.1: debounced paged search owned by the VM. */
    fun setQuery(query: String) {
        _state.update { it.copy(query = query) }
        searchJob?.cancel()
        loadMoreJob?.cancel()
        refreshJob?.cancel()
        searchJob = viewModelScope.launch(Dispatchers.IO) {
            kotlinx.coroutines.delay(300)
            if (isActive) refresh()
        }
    }

    fun loadMore() {
        val snap = _state.value
        if (snap.loadingMore || snap.loading || !snap.hasMore) return
        val expectedGen = requestGen
        val expectedKey = currentRequestKey(snap)
        val statusParam = statusFilterForLabel(snap.filter)
        val queryParam = snap.query
        val offset = snap.releases.size.toLong()
        loadMoreJob?.cancel()
        loadMoreJob = viewModelScope.launch(Dispatchers.IO) {
            _state.update { it.copy(loadingMore = true) }
            try {
                val page = ffi {
                    core.libraryListPage(queryParam, statusParam, offset, PAGE_LIMIT)
                }
                if (!shouldApplyPageResult(expectedGen, requestGen, expectedKey, currentRequestKey())) {
                    return@launch
                }
                _state.update { cur ->
                    val seen = cur.releases.map { r -> r.optString("release_id") }.toSet()
                    val merged = cur.releases + page.rows.filter { r ->
                        val id = r.optString("release_id")
                        id.isBlank() || id !in seen
                    }
                    cur.copy(
                        releases = merged,
                        hasMore = page.hasMore,
                        totalMatching = page.totalMatching,
                        loadingMore = false,
                    )
                }
            } catch (e: MvException) {
                if (shouldApplyPageResult(expectedGen, requestGen, expectedKey, currentRequestKey())) {
                    _state.update { it.copy(loadingMore = false, error = e) }
                }
            }
        }
    }

    fun dismissBanner() {
        _state.update { it.copy(infoLine = null, error = null) }
    }

    private companion object {
        const val PAGE_LIMIT = 100L
    }

    fun refresh() {
        val snap = _state.value
        val expectedGen = ++requestGen
        val expectedKey = currentRequestKey(snap)
        val statusParam = statusFilterForLabel(snap.filter)
        val queryParam = snap.query
        loadMoreJob?.cancel()
        refreshJob?.cancel()
        refreshJob = viewModelScope.launch(Dispatchers.IO) {
            _state.update { it.copy(loading = true, loadingMore = false, error = null) }
            try {
                val page = ffi {
                    core.libraryListPage(queryParam, statusParam, 0L, PAGE_LIMIT)
                }
                if (!shouldApplyPageResult(expectedGen, requestGen, expectedKey, currentRequestKey())) {
                    return@launch
                }
                val st = JSONObject(ffi { core.catalogStatus() })
                val hasId = runCatching { core.identityExists() }.getOrDefault(false)
                val tgAuth = runCatching { JSONObject(core.tgStatus()).optBoolean("authorized", false) }.getOrDefault(false)
                val chArr = runCatching { JSONArray(core.channelList()) }.getOrNull()
                val chs = if (chArr != null) (0 until chArr.length()).map { chArr.getJSONObject(it) } else emptyList()
                if (!shouldApplyPageResult(expectedGen, requestGen, expectedKey, currentRequestKey())) {
                    return@launch
                }
                _state.update {
                    it.copy(
                        releases = page.rows,
                        hasMore = page.hasMore,
                        totalMatching = page.totalMatching,
                        status = st,
                        loading = false,
                        hasIdentity = hasId,
                        hasTelegram = tgAuth,
                        hasMetadataChannel = chs.any { c -> c.optString("kind") == "metadata" },
                        hasStorageChannel = chs.any { c -> c.optString("kind") == "storage" },
                        hasConfirmedChannel = chs.any { c -> c.optString("kind") == "storage" && c.optBoolean("verified") },
                    )
                }
            } catch (e: MvException) {
                if (shouldApplyPageResult(expectedGen, requestGen, expectedKey, currentRequestKey())) {
                    _state.update { it.copy(loading = false, error = e) }
                }
            }
        }
    }

    fun publishSnapshot() {
        viewModelScope.launch(Dispatchers.IO) {
            _state.update { it.copy(busy = true, error = null, infoLine = null) }
            try {
                val msg = ffi { core.catalogSnapshot() }
                _state.update { it.copy(busy = false, infoLine = msg) }
                refresh()
            } catch (e: MvException) {
                _state.update { it.copy(busy = false, error = e) }
            }
        }
    }

    class Factory(private val core: MvAndroidCore) : ViewModelProvider.Factory {
        @Suppress("UNCHECKED_CAST")
        override fun <T : ViewModel> create(modelClass: Class<T>): T = MvLibraryViewModel(core) as T
    }
}

data class ReleaseJobGroup(
    val releaseId: String,
    val title: String,
    val rows: List<JSONObject>,
    val verifiedCount: Int,
    val totalCount: Int,
    val uploadingCount: Int,
    val failedCount: Int,
    val pendingCount: Int,
    val maxNextPart: Long,
    val releaseStatus: String = "",
    val lastError: String? = null,
)

data class JobsUiState(
    val groups: List<ReleaseJobGroup> = emptyList(),
    val loading: Boolean = true,
    val floodBanner: String? = null,
    val infoLine: String? = null,
    val error: MvException? = null,
)

class JobsViewModel(private val core: MvAndroidCore) : ViewModel() {
    private val _state = MutableStateFlow(JobsUiState())
    val state: StateFlow<JobsUiState> = _state.asStateFlow()

    init {
        refresh()
    }

    fun refresh() {
        viewModelScope.launch(Dispatchers.IO) {
            _state.update { it.copy(loading = true, error = null) }
            try {
                val summaries = ffi { core.jobGroupsSummary() }
                val grouped = summaries.map { s ->
                    ReleaseJobGroup(
                        releaseId = s.releaseId,
                        title = s.title.ifBlank { s.releaseId },
                        rows = emptyList(),
                        verifiedCount = s.verifiedRows,
                        totalCount = s.totalRows,
                        uploadingCount = s.runningRows,
                        failedCount = s.failedRows,
                        pendingCount = s.pendingRows,
                        maxNextPart = 0L,
                        releaseStatus = s.releaseStatus,
                        lastError = s.lastError,
                    )
                }

                val gov = runCatching { JSONObject(core.governorDiagnostics()) }.getOrNull()
                val banner = gov?.let {
                    val recent = it.optLong("recent_flood_events", 0L)
                    val budget = it.optLong("flood_event_budget", 64L)
                    if (recent > 0) "Telegram cooldown pacing active: $recent / $budget flood-wait events recorded." else null
                }

                _state.update {
                    it.copy(
                        groups = grouped,
                        loading = false,
                        floodBanner = banner,
                    )
                }
            } catch (e: MvException) {
                _state.update { it.copy(loading = false, error = e) }
            }
        }
    }

    fun retryAllPending() {
        viewModelScope.launch(Dispatchers.IO) {
            try {
                ffi { core.jobRetry("") }
                _state.update { it.copy(infoLine = "Paused and failed jobs reset to pending.") }
                refresh()
            } catch (e: MvException) {
                _state.update { it.copy(error = e) }
            }
        }
    }

    fun cleanFinished() {
        viewModelScope.launch(Dispatchers.IO) {
            try {
                val removed = ffi { core.jobClean() }
                _state.update { it.copy(infoLine = "Cleaned $removed verified job row(s).") }
                refresh()
            } catch (e: MvException) {
                _state.update { it.copy(error = e) }
            }
        }
    }

    class Factory(private val core: MvAndroidCore) : ViewModelProvider.Factory {
        @Suppress("UNCHECKED_CAST")
        override fun <T : ViewModel> create(modelClass: Class<T>): T = JobsViewModel(core) as T
    }
}

/**
 * SAF batch/folder discovery helper (P1.5):
 * Enumerates candidate files via DocumentsContract without unbounded reads
 * and records reasons for skipped items (unsupported extension or empty).
 */
data class BatchMediaCandidate(
    val uri: Uri,
    val name: String,
    val sizeBytes: Long,
)

data class SkippedMediaCandidate(
    val name: String,
    val reason: String,
)

data class PreflightScanResult(
    val valid: List<BatchMediaCandidate>,
    val skipped: List<SkippedMediaCandidate>,
)

object SafBatchScanner {
    val SUPPORTED_EXTENSIONS = setOf(
        "mkv", "mp4", "m4v", "mov", "avi", "webm", "ts", "m2ts",
        "flac", "mp3", "m4a", "opus", "ogg", "wav",
    )

    fun resolveDisplayName(ctx: Context, uri: Uri): String {
        ctx.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (idx >= 0) {
                    val v = c.getString(idx)
                    if (!v.isNullOrBlank()) return v
                }
            }
        }
        return uri.lastPathSegment?.substringAfterLast('/') ?: "media.bin"
    }

    private fun resolveSize(ctx: Context, uri: Uri): Long {
        ctx.contentResolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                val idx = c.getColumnIndex(OpenableColumns.SIZE)
                if (idx >= 0 && !c.isNull(idx)) return c.getLong(idx)
            }
        }
        return -1L
    }

    fun inspectUris(ctx: Context, uris: List<Uri>, allowAnyExtension: Boolean): PreflightScanResult {
        val valid = mutableListOf<BatchMediaCandidate>()
        val skipped = mutableListOf<SkippedMediaCandidate>()
        val seenNames = mutableSetOf<String>()

        for (uri in uris) {
            val name = resolveDisplayName(ctx, uri)
            val ext = name.substringAfterLast('.', "").lowercase(Locale.US)
            val size = resolveSize(ctx, uri)
            when {
                size == 0L -> skipped += SkippedMediaCandidate(name, "Empty file (0 B)")
                !seenNames.add(name) -> skipped += SkippedMediaCandidate(name, "Duplicate filename in batch")
                !allowAnyExtension && ext !in SUPPORTED_EXTENSIONS ->
                    skipped += SkippedMediaCandidate(name, "Unsupported extension (.$ext) — toggle 'Allow any extension' to include")
                else -> valid += BatchMediaCandidate(uri, name, size.coerceAtLeast(0L))
            }
        }
        return PreflightScanResult(valid, skipped)
    }

    fun scanFolderTree(ctx: Context, treeUri: Uri, allowAnyExtension: Boolean, maxEntries: Int = 200): PreflightScanResult {
        val valid = mutableListOf<BatchMediaCandidate>()
        val skipped = mutableListOf<SkippedMediaCandidate>()
        val seenNames = mutableSetOf<String>()

        fun walk(docId: String, depth: Int) {
            if (depth > 4 || valid.size + skipped.size >= maxEntries) return
            val childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, docId)
            val cols = arrayOf(
                DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                DocumentsContract.Document.COLUMN_MIME_TYPE,
                DocumentsContract.Document.COLUMN_SIZE,
            )
            ctx.contentResolver.query(childrenUri, cols, null, null, null)?.use { c ->
                while (c.moveToNext() && valid.size + skipped.size < maxEntries) {
                    val childId = c.getString(0) ?: continue
                    val name = c.getString(1) ?: childId
                    val mime = c.getString(2) ?: ""
                    val size = if (!c.isNull(3)) c.getLong(3) else -1L
                    if (mime == DocumentsContract.Document.MIME_TYPE_DIR) {
                        walk(childId, depth + 1)
                    } else {
                        val docUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, childId)
                        val ext = name.substringAfterLast('.', "").lowercase(Locale.US)
                        when {
                            size == 0L -> skipped += SkippedMediaCandidate(name, "Empty file (0 B)")
                            !seenNames.add(name) -> skipped += SkippedMediaCandidate(name, "Duplicate filename")
                            !allowAnyExtension && ext !in SUPPORTED_EXTENSIONS ->
                                skipped += SkippedMediaCandidate(name, "Unsupported extension (.$ext)")
                            else -> valid += BatchMediaCandidate(docUri, name, size.coerceAtLeast(0L))
                        }
                    }
                }
            }
        }

        runCatching {
            val rootId = DocumentsContract.getTreeDocumentId(treeUri)
            walk(rootId, 0)
        }.onFailure {
            skipped += SkippedMediaCandidate("Folder access", it.message ?: "Unable to read selected folder")
        }
        return PreflightScanResult(valid, skipped)
    }
}


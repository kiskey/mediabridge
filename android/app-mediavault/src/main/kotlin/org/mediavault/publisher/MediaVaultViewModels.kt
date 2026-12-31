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
import org.mediavault.shared.MvTitleEditionPage
import org.mediavault.shared.MvTitleGroup
import org.mediavault.shared.ffi
import java.util.Locale

data class MvLibraryUiState(
    /** 30.8 audit: server-paginated logical title groups — a title is never
     *  split across release-row page boundaries. */
    val titleGroups: List<MvTitleGroup> = emptyList(),
    val publishingGroups: Int = 0,
    val failedGroups: Int = 0,
    val stagedGroups: Int = 0,
    val activeGroups: Int = 0,
    val withdrawnGroups: Int = 0,
    val expandedTitles: Set<String> = emptySet(),
    val editionsByTitle: Map<String, MvTitleEditionPage> = emptyMap(),
    val loadingEditions: Set<String> = emptySet(),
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
        val offset = snap.titleGroups.size.toLong()
        loadMoreJob?.cancel()
        loadMoreJob = viewModelScope.launch(Dispatchers.IO) {
            _state.update { it.copy(loadingMore = true) }
            try {
                val page = ffi {
                    core.libraryTitleGroupsPage(queryParam, statusParam, offset, PAGE_LIMIT)
                }
                if (!shouldApplyPageResult(expectedGen, requestGen, expectedKey, currentRequestKey())) {
                    return@launch
                }
                _state.update { cur ->
                    val seen = cur.titleGroups.mapTo(HashSet()) { g -> g.titleId }
                    val merged = cur.titleGroups + page.rows.filter { g -> seen.add(g.titleId) }
                    cur.copy(
                        titleGroups = merged,
                        publishingGroups = page.publishingGroups,
                        failedGroups = page.failedGroups,
                        stagedGroups = page.stagedGroups,
                        activeGroups = page.activeGroups,
                        withdrawnGroups = page.withdrawnGroups,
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

    fun toggleGroupExpanded(titleId: String) {
        val cur = _state.value
        if (titleId in cur.expandedTitles) {
            _state.update { it.copy(expandedTitles = it.expandedTitles - titleId) }
            return
        }
        _state.update { it.copy(expandedTitles = it.expandedTitles + titleId) }
        if (titleId !in cur.editionsByTitle && titleId !in cur.loadingEditions) {
            loadEditions(titleId, append = false)
        }
    }

    fun loadEditions(titleId: String, append: Boolean = false) {
        val snap = _state.value
        if (titleId in snap.loadingEditions) return
        val expectedKey = currentRequestKey(snap)
        val statusParam = statusFilterForLabel(snap.filter)
        val existing = if (append) snap.editionsByTitle[titleId] else null
        val offset = existing?.rows?.size?.toLong() ?: 0L
        viewModelScope.launch(Dispatchers.IO) {
            _state.update { it.copy(loadingEditions = it.loadingEditions + titleId) }
            try {
                val page = ffi {
                    core.libraryTitleEditions(titleId, statusParam, offset, EDITIONS_PAGE_LIMIT)
                }
                if (expectedKey != currentRequestKey()) return@launch
                _state.update { cur ->
                    val merged = if (append && cur.editionsByTitle[titleId] != null) {
                        val prev = cur.editionsByTitle.getValue(titleId)
                        val seen = prev.rows.mapTo(HashSet()) { r -> r.releaseId }
                        page.copy(rows = prev.rows + page.rows.filter { r -> seen.add(r.releaseId) })
                    } else {
                        page
                    }
                    cur.copy(
                        editionsByTitle = cur.editionsByTitle + (titleId to merged),
                        loadingEditions = cur.loadingEditions - titleId,
                    )
                }
            } catch (e: MvException) {
                _state.update { it.copy(loadingEditions = it.loadingEditions - titleId, error = e) }
            }
        }
    }

    fun dismissBanner() {
        _state.update { it.copy(infoLine = null, error = null) }
    }

    private companion object {
        const val PAGE_LIMIT = 50L
        const val EDITIONS_PAGE_LIMIT = 50L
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
                    core.libraryTitleGroupsPage(queryParam, statusParam, 0L, PAGE_LIMIT)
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
                val activeTitleIds = page.rows.mapTo(HashSet()) { it.titleId }
                val keepExpanded = snap.expandedTitles.filterTo(HashSet()) { it in activeTitleIds }
                _state.update {
                    it.copy(
                        titleGroups = page.rows,
                        publishingGroups = page.publishingGroups,
                        failedGroups = page.failedGroups,
                        stagedGroups = page.stagedGroups,
                        activeGroups = page.activeGroups,
                        withdrawnGroups = page.withdrawnGroups,
                        expandedTitles = keepExpanded,
                        editionsByTitle = emptyMap(),
                        loadingEditions = emptySet(),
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
                // Re-hydrate already-expanded groups so edition rows stay fresh after actions.
                for (tid in keepExpanded) {
                    loadEditions(tid, append = false)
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
    val distinctObjectCount: Int = 0,
    val verifiedObjectCount: Int = 0,
    val releaseStatus: String = "",
    val lastError: String? = null,
    val updatedAt: String? = null,
)

/**
 * Hard-stop helper for MediaVault "Reset & retry" (audit §3.6 / §5.5):
 * never starts the foreground publish service when resetting failed rows throws.
 */
internal fun executeJobRetryAndStart(
    reset: () -> Unit,
    onStart: () -> Unit,
    onError: (Throwable) -> Unit,
): Boolean {
    val result = runCatching(reset)
    if (result.isFailure) {
        onError(result.exceptionOrNull() ?: IllegalStateException("jobRetry failed"))
        return false
    }
    onStart()
    return true
}

/**
 * Formats upload progress unambiguously, distinguishing replica-upload journal
 * rows from distinct media objects (audit §5.3).
 */
internal fun formatJobReplicaSummary(g: ReleaseJobGroup): String = buildString {
    append("${g.verifiedCount}/${g.totalCount} replica uploads verified")
    if (g.distinctObjectCount > 0) {
        append(" • ${g.verifiedObjectCount}/${g.distinctObjectCount} objects")
    }
    if (g.uploadingCount > 0) append(" • ${g.uploadingCount} active")
    if (g.failedCount > 0) append(" • ${g.failedCount} failed")
    if (g.pendingCount > 0) append(" • ${g.pendingCount} pending")
}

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
                        distinctObjectCount = s.distinctObjectCount,
                        verifiedObjectCount = s.verifiedObjectCount,
                        releaseStatus = s.releaseStatus,
                        lastError = s.lastError,
                        updatedAt = s.updatedAt,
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

    fun retryAllPending(context: android.content.Context? = null) {
        viewModelScope.launch(Dispatchers.IO) {
            try {
                val targetIds = runCatching { core.jobGroupsSummary() }
                    .getOrDefault(emptyList())
                    .filter { g -> g.failedRows > 0 || g.pendingRows > 0 }
                    .map { it.releaseId }
                    .distinct()
                ffi { core.jobRetry("") }
                if (context != null && targetIds.isNotEmpty()) {
                    targetIds.drop(1).forEach { PublishCoordinator.onQueued(it) }
                    PublishService.startPublish(context, targetIds.first())
                }
                _state.update {
                    it.copy(
                        infoLine = if (targetIds.isNotEmpty()) {
                            "Reset and queued ${targetIds.size} release(s) to retry."
                        } else {
                            "Paused and failed jobs reset to pending."
                        },
                    )
                }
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

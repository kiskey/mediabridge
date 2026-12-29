package org.mediavault.consumer

import android.content.SharedPreferences
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONObject
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.MvException
import org.mediavault.shared.ffi

/**
 * Follow-up audit §2 / §8.3: ONE app-wide owner of the global discovery
 * operation, shared by Library and Discover.
 *
 * - Single-flight: a second "Check now" tap focuses the running operation
 *   (Rust `discover_start` also enforces a native single-flight guard).
 * - Incremental: `discover_status` is polled at a bounded interval while the
 *   operation runs; after EVERY committed publisher batch the coordinator
 *   bumps [DiscoveryUiState.catalogRevision] so any visible screen can
 *   refresh its rows from the local database — no navigation needed.
 * - The phase/counts below are typed DTO values from Rust, not ad-hoc JSON keys.
 */
object DiscoveryCoordinator {
    private const val KEY_SYNC_REPORT_JSON = "last_sync_report_json"
    private const val KEY_SYNC_AT_MS = "last_sync_at_ms"
    private const val POLL_MS_ACTIVE = 500L
    // Follow-up2 audit P2.1: adaptive interval — fast while publisher batches
    // are committing, relaxed during directory/Nostr waiting phases.
    private const val POLL_MS_WAITING = 1000L
    // Follow-up2 audit P2.3: coalesce catalog refreshes when several
    // publisher commits land close together.
    private const val CATALOG_DEBOUNCE_MS = 800L

    data class DiscoveryUiState(
        val active: Boolean = false,
        val operationId: Long = 0L,
        val phase: String = "",
        /** Follow-up2 audit P1.5: cancel requested, batches still draining. */
        val cancelling: Boolean = false,
        val totalPublishers: Int = 0,
        val completedPublishers: Int = 0,
        val currentPublisher: String = "",
        val recordsSeen: Int = 0,
        val accepted: Int = 0,
        val appliedUpdates: Int = 0,
        val publishersFailed: Int = 0,
        val stale: Int = 0,
        val lastError: String? = null,
        val finished: Boolean = false,
        val finalReportJson: String? = null,
        val lastSyncAtMs: Long = 0L,
        val error: MvException? = null,
        /** Bumped after every committed publisher batch → Library refreshes rows. */
        val catalogRevision: Int = 0,
        /** Bumped when the publisher list changed (import/remove/sync/final). */
        val publishersRevision: Int = 0,
    )

    private val _state = MutableStateFlow(DiscoveryUiState())
    val state: StateFlow<DiscoveryUiState> = _state.asStateFlow()

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    /** Human-readable phase label for UI. */
    fun phaseLabel(s: DiscoveryUiState): String = when (s.phase) {
        "scanning_directory" -> "Scanning directory source…"
        "discovering_nostr" -> "Discovering Nostr announcements…"
        "syncing" -> if (s.totalPublishers > 0) {
            "Syncing publisher ${s.completedPublishers + 1} of ${s.totalPublishers}" +
                (s.currentPublisher.takeIf { it.isNotBlank() }?.let { " — $it" } ?: "")
        } else {
            "Syncing publishers…"
        }
        "cancelled" -> "Cancelled"
        "failed" -> "Failed"
        else -> if (s.finished) "Done" else "Preparing discovery…"
    }

    /**
     * Starts (or focuses) the global discovery operation. Safe to call from
     * any screen: while an operation is active this is a no-op.
     */
    fun checkNow(core: SbAndroidCore, prefs: SharedPreferences) {
        if (_state.value.active) return
        _state.update {
            it.copy(
                active = true,
                finished = false,
                finalReportJson = null,
                error = null,
                lastError = null,
                phase = "",
                completedPublishers = 0,
                totalPublishers = 0,
                currentPublisher = "",
            )
        }
        scope.launch {
            try {
                val start = ffi { core.discoverStart() }
                val opId = start.operationId
                _state.update { it.copy(operationId = opId) }
                var lastCompleted = -1
                var lastPublishersChanged = false
                var catalogDirty = false
                var lastCatalogBumpAt = 0L
                while (isActive) {
                    val prog = ffi { core.discoverStatus(opId) }
                    val completedChanged = prog.completedPublishers != lastCompleted
                    lastCompleted = prog.completedPublishers
                    if (completedChanged && prog.completedPublishers > 0) catalogDirty = true
                    // Follow-up2 audit P1.6: new publishers accepted mid-run
                    // refresh Discover's list immediately (not only at the end).
                    val publishersChangedNow = prog.publishersChanged && !lastPublishersChanged
                    lastPublishersChanged = prog.publishersChanged
                    val now = System.currentTimeMillis()
                    val bumpCatalog = catalogDirty && (now - lastCatalogBumpAt) >= CATALOG_DEBOUNCE_MS
                    if (bumpCatalog) {
                        catalogDirty = false
                        lastCatalogBumpAt = now
                    }
                    _state.update { st ->
                        st.copy(
                            phase = prog.phase,
                            totalPublishers = prog.totalPublishers,
                            completedPublishers = prog.completedPublishers,
                            currentPublisher = prog.currentPublisher,
                            recordsSeen = prog.recordsSeen,
                            accepted = prog.accepted,
                            appliedUpdates = prog.appliedUpdates,
                            publishersFailed = prog.publishersFailed,
                            stale = prog.stale,
                            lastError = prog.lastError,
                            cancelling = prog.cancelling,
                            catalogRevision = if (bumpCatalog) st.catalogRevision + 1 else st.catalogRevision,
                            publishersRevision =
                                if (publishersChangedNow) st.publishersRevision + 1 else st.publishersRevision,
                        )
                    }
                    if (prog.finished) {
                        // Flush any coalesced catalog change on completion.
                        _state.update { st ->
                            st.copy(
                                catalogRevision =
                                    if (catalogDirty) st.catalogRevision + 1 else st.catalogRevision,
                            )
                        }
                        val now = System.currentTimeMillis()
                        prog.finalReport?.let { rep ->
                            prefs.edit()
                                .putString(KEY_SYNC_REPORT_JSON, rep.toString())
                                .putLong(KEY_SYNC_AT_MS, now)
                                .apply()
                        }
                        _state.update {
                            it.copy(
                                active = false,
                                finished = true,
                                finalReportJson = prog.finalReport?.toString(),
                                lastSyncAtMs = now,
                                publishersRevision = it.publishersRevision + 1,
                            )
                        }
                        return@launch
                    }
                    delay(if (prog.phase == "syncing") POLL_MS_ACTIVE else POLL_MS_WAITING)
                }
            } catch (e: MvException) {
                _state.update {
                    it.copy(
                        active = false,
                        finished = true,
                        phase = "failed",
                        error = e,
                    )
                }
            }
        }
    }

    /** Requests cancellation of the active operation (committed batches stay). */
    fun cancel(core: SbAndroidCore) {
        val opId = _state.value.operationId
        if (opId == 0L) return
        scope.launch {
            runCatching { ffi { core.discoverCancel(opId) } }
        }
    }

    /** Notifies observers that local catalog/publisher data changed (e.g. a
     * single-publisher sync committed) so visible screens refresh once. */
    fun notifyDataChanged(publishersChanged: Boolean = true) {
        _state.update {
            it.copy(
                catalogRevision = it.catalogRevision + 1,
                publishersRevision = if (publishersChanged) it.publishersRevision + 1 else it.publishersRevision,
            )
        }
    }

    fun hydrate(prefs: SharedPreferences) {
        val at = prefs.getLong(KEY_SYNC_AT_MS, 0L)
        if (at > 0L) {
            _state.update { it.copy(lastSyncAtMs = at, finalReportJson = prefs.getString(KEY_SYNC_REPORT_JSON, null)) }
        }
    }
}


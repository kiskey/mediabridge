package org.mediavault.publisher

import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.shared.ChecklistStep
import org.mediavault.shared.ConfigSecretCodec
import org.mediavault.shared.MvException

/**
 * Pure Kotlin helper for MediaVault's full `mv_meta::ExtractedMeta` model (P1.4),
 * non-destructive `mv.ai-meta` merging, FloodWait parsing, and setup checklist state.
 *
 * CRITICAL CONTRACT (`crates/mv-meta/src/lib.rs`):
 * `mv_meta::Provenance` ONLY accepts:
 *   unknown | filename | folder | ai_suggested | external_database | publisher_confirmed
 * User edits MUST write `"publisher_confirmed"`. Writing `"user"` causes serde
 * deserialization failure inside `stage_add`!
 */
data class MetaFieldState(
    val value: String = "",
    val provenance: String = "unknown",
)

data class EditableMetaForm(
    val kind: MetaFieldState = MetaFieldState("movie", "unknown"),
    val primaryTitle: MetaFieldState = MetaFieldState(),
    val year: MetaFieldState = MetaFieldState(),
    val season: MetaFieldState = MetaFieldState(),
    val episode: MetaFieldState = MetaFieldState(),
    val episodeTitle: MetaFieldState = MetaFieldState(),
    val imdbId: MetaFieldState = MetaFieldState(),
    val resolution: MetaFieldState = MetaFieldState(),
    val codec: MetaFieldState = MetaFieldState(),
    val hdr: MetaFieldState = MetaFieldState(),
    val source: MetaFieldState = MetaFieldState(),
    val edition: MetaFieldState = MetaFieldState(),
    val releaseGroup: MetaFieldState = MetaFieldState(),
    val container: MetaFieldState = MetaFieldState(),
    val durationSeconds: MetaFieldState = MetaFieldState(),
    val audioLangs: MetaFieldState = MetaFieldState(),
    val subtitleLangs: MetaFieldState = MetaFieldState(),
    val baselineJson: String = "{}",
    val aiWarnings: List<String> = emptyList(),
    /** Follow-up2 30.3: human-readable lines for EVERY normalized AI field
     *  the review form has no dedicated editor for (original_title, end_year,
     *  tmdb/tvdb ids, full track details, cut, dual_audio, confidence…) —
     *  nothing the model returned is hidden from the user. */
    val aiExtras: List<String> = emptyList(),
    /** Follow-up2 30.3: the FULL normalized mv.ai-meta JSON (retained for the
     *  details expander; never re-parsed into editable fields). */
    val aiRawJson: String? = null,
)

data class AiMergeResult(
    val form: EditableMetaForm,
    val appliedFieldsCount: Int,
    val warnings: List<String>,
)

data class AiEvidenceRow(
    val section: String,
    val label: String,
    val value: String,
)

object MetaReviewHelper {
    const val PROVENANCE_UNKNOWN = "unknown"
    const val PROVENANCE_FILENAME = "filename"
    const val PROVENANCE_FOLDER = "folder"
    const val PROVENANCE_AI = "ai_suggested"
    const val PROVENANCE_CONFIRMED = "publisher_confirmed"

    fun parseExtractedMeta(rawJson: String): EditableMetaForm {
        val doc = runCatching { JSONObject(rawJson) }.getOrElse { JSONObject() }
        fun strField(key: String, defaultValue: String = ""): MetaFieldState {
            val obj = doc.optJSONObject(key) ?: return MetaFieldState(defaultValue, PROVENANCE_UNKNOWN)
            val v = if (obj.isNull("value")) "" else obj.optString("value", "")
            val prov = obj.optString("provenance", PROVENANCE_UNKNOWN).ifBlank { PROVENANCE_UNKNOWN }
            return MetaFieldState(v.takeIf { it != "null" } ?: defaultValue, prov)
        }
        fun numField(key: String): MetaFieldState {
            val obj = doc.optJSONObject(key) ?: return MetaFieldState("", PROVENANCE_UNKNOWN)
            if (obj.isNull("value")) return MetaFieldState("", PROVENANCE_UNKNOWN)
            val raw = obj.opt("value")?.toString()?.takeIf { it != "null" } ?: ""
            val prov = obj.optString("provenance", PROVENANCE_UNKNOWN).ifBlank { PROVENANCE_UNKNOWN }
            return MetaFieldState(raw, prov)
        }
        fun listField(key: String): MetaFieldState {
            val obj = doc.optJSONObject(key) ?: return MetaFieldState("", PROVENANCE_UNKNOWN)
            val arr = obj.optJSONArray("value") ?: return MetaFieldState("", PROVENANCE_UNKNOWN)
            val items = (0 until arr.length()).mapNotNull { arr.optString(it).takeIf { s -> s.isNotBlank() && s != "null" } }
            val prov = obj.optString("provenance", PROVENANCE_UNKNOWN).ifBlank { PROVENANCE_UNKNOWN }
            return MetaFieldState(items.joinToString(", "), prov)
        }

        val kindState = strField("kind", "movie").let {
            if (it.value.isBlank()) it.copy(value = "movie") else it
        }
        return EditableMetaForm(
            kind = kindState,
            primaryTitle = strField("primary_title"),
            year = numField("year"),
            season = numField("season"),
            episode = numField("episode"),
            episodeTitle = strField("episode_title"),
            imdbId = strField("imdb_id"),
            resolution = strField("resolution"),
            codec = strField("codec"),
            hdr = strField("hdr"),
            source = strField("source"),
            edition = strField("edition"),
            releaseGroup = strField("release_group"),
            container = strField("container"),
            durationSeconds = numField("duration_seconds"),
            audioLangs = listField("audio_langs"),
            subtitleLangs = listField("subtitle_langs"),
            baselineJson = rawJson,
        )
    }

    /**
     * Builds valid `mv_meta::ExtractedMeta` JSON ready for `core.stageAdd(...)`.
     * Sanitizes provenance values so any `"user"` / unrecognized provenance is
     * safely mapped to `"publisher_confirmed"`.
     */
    fun toExtractedMetaJson(form: EditableMetaForm): String {
        val doc = runCatching { JSONObject(form.baselineJson) }.getOrElse { JSONObject() }

        fun sanitizeProv(p: String): String = when (p) {
            PROVENANCE_FILENAME, PROVENANCE_FOLDER, PROVENANCE_AI,
            "external_database", PROVENANCE_CONFIRMED, PROVENANCE_UNKNOWN -> p
            else -> PROVENANCE_CONFIRMED
        }

        fun setStr(key: String, state: MetaFieldState) {
            val trimmed = state.value.trim()
            if (trimmed.isEmpty()) {
                doc.remove(key)
            } else {
                doc.put(key, JSONObject().put("value", trimmed).put("provenance", sanitizeProv(state.provenance)))
            }
        }

        fun setInt(key: String, state: MetaFieldState) {
            val num = state.value.trim().toLongOrNull()
            if (num == null) {
                doc.remove(key)
            } else {
                doc.put(key, JSONObject().put("value", num).put("provenance", sanitizeProv(state.provenance)))
            }
        }

        fun setDouble(key: String, state: MetaFieldState) {
            val num = state.value.trim().toDoubleOrNull()
            if (num == null || num < 0.0) {
                doc.remove(key)
            } else {
                doc.put(key, JSONObject().put("value", num).put("provenance", sanitizeProv(state.provenance)))
            }
        }

        fun setList(key: String, state: MetaFieldState) {
            val items = state.value.split(",").map { it.trim() }.filter { it.isNotEmpty() }
            if (items.isEmpty()) {
                doc.remove(key)
            } else {
                doc.put(key, JSONObject().put("value", JSONArray(items)).put("provenance", sanitizeProv(state.provenance)))
            }
        }

        setStr("kind", form.kind)
        setStr("primary_title", form.primaryTitle)
        setInt("year", form.year)
        if (form.kind.value != "movie") {
            setInt("season", form.season)
            setInt("episode", form.episode)
            setStr("episode_title", form.episodeTitle)
        } else {
            doc.remove("season")
            doc.remove("episode")
            doc.remove("episode_title")
        }
        setStr("imdb_id", form.imdbId)
        setStr("resolution", form.resolution)
        setStr("codec", form.codec)
        setStr("hdr", form.hdr)
        setStr("source", form.source)
        setStr("edition", form.edition)
        setStr("release_group", form.releaseGroup)
        setStr("container", form.container)
        setDouble("duration_seconds", form.durationSeconds)
        setList("audio_langs", form.audioLangs)
        setList("subtitle_langs", form.subtitleLangs)
        return doc.toString(2)
    }

    /**
     * Merges `mv_meta::ai::AiMeta` into [current] ONLY for fields that are blank
     * or were not explicitly confirmed by the user (`provenance != publisher_confirmed`).
     */
    fun mergeAiMeta(current: EditableMetaForm, aiMetaJson: String, overrideConfirmed: Boolean = false): AiMergeResult {
        val ai = runCatching { JSONObject(aiMetaJson) }.getOrNull()
            ?: return AiMergeResult(current, 0, listOf("Unreadable AI response"))

        var updated = current
        var count = 0

        fun acceptIfEligible(state: MetaFieldState, candidate: String?): MetaFieldState {
            val clean = candidate?.trim()?.takeIf { it.isNotEmpty() && it != "null" } ?: return state
            val userEdited = state.provenance == PROVENANCE_CONFIRMED && state.value.isNotBlank()
            if (userEdited && !overrideConfirmed) return state
            if (state.value.isBlank() || state.provenance != PROVENANCE_CONFIRMED) {
                count++
                return MetaFieldState(clean, PROVENANCE_AI)
            }
            return state
        }

        val kindCand = ai.optString("kind").takeIf { it in setOf("movie", "series", "episode") }
        updated = updated.copy(kind = acceptIfEligible(updated.kind, kindCand))

        ai.optJSONObject("title")?.let { t ->
            updated = updated.copy(
                primaryTitle = acceptIfEligible(updated.primaryTitle, t.optString("primary_title")),
                year = acceptIfEligible(
                    updated.year,
                    if (t.has("year") && !t.isNull("year")) t.optLong("year").takeIf { it > 0 }?.toString() else null,
                ),
            )
            val ext = t.optJSONArray("external_ids")
            if (ext != null) {
                for (i in 0 until ext.length()) {
                    val item = ext.optJSONObject(i) ?: continue
                    if (item.optString("provider").equals("imdb", ignoreCase = true)) {
                        updated = updated.copy(imdbId = acceptIfEligible(updated.imdbId, item.optString("id")))
                    }
                }
            }
        }

        ai.optJSONObject("series")?.let { s ->
            updated = updated.copy(
                season = acceptIfEligible(updated.season, if (s.has("season") && !s.isNull("season")) s.optLong("season").toString() else null),
                episode = acceptIfEligible(updated.episode, if (s.has("episode") && !s.isNull("episode")) s.optLong("episode").toString() else null),
                episodeTitle = acceptIfEligible(updated.episodeTitle, s.optString("episode_title")),
            )
        }

        ai.optJSONObject("release")?.let { r ->
            val videos = r.optJSONArray("video")
            val v0 = if (videos != null && videos.length() > 0) videos.optJSONObject(0) else null
            if (v0 != null) {
                updated = updated.copy(
                    resolution = acceptIfEligible(updated.resolution, v0.optString("resolution")),
                    codec = acceptIfEligible(updated.codec, v0.optString("codec")),
                    hdr = acceptIfEligible(updated.hdr, v0.optString("hdr")),
                    source = acceptIfEligible(updated.source, v0.optString("source")),
                )
            }
            fun joinLangs(arr: JSONArray?): String? {
                if (arr == null || arr.length() == 0) return null
                val list = (0 until arr.length()).mapNotNull { i ->
                    arr.optJSONObject(i)?.optString("lang_bcp47")?.takeIf { it.isNotBlank() && it != "null" }
                }
                return if (list.isEmpty()) null else list.distinct().joinToString(", ")
            }
            updated = updated.copy(
                audioLangs = acceptIfEligible(updated.audioLangs, joinLangs(r.optJSONArray("audio"))),
                subtitleLangs = acceptIfEligible(updated.subtitleLangs, joinLangs(r.optJSONArray("subtitles"))),
                edition = acceptIfEligible(updated.edition, r.optString("edition")),
                releaseGroup = acceptIfEligible(updated.releaseGroup, r.optString("release_group")),
                container = acceptIfEligible(updated.container, r.optString("container")),
            )
        }

        // ---- Follow-up2 30.3: surface EVERY remaining normalized field so the
        // review screen never silently hides what the AI returned. These are
        // display-only (the form has no dedicated editors); they ride along
        // and are shown in the "Full AI enrichment" section.
        val extras = mutableListOf<String>()
        ai.optJSONObject("title")?.let { t ->
            t.optString("original_title").takeIf { it.isNotBlank() && it != "null" }?.let {
                extras.add("original title: $it")
            }
            if (t.has("end_year") && !t.isNull("end_year")) extras.add("end year: ${t.optLong("end_year")}")
            t.optJSONArray("external_ids")?.let { ext ->
                for (i in 0 until ext.length()) {
                    val item = ext.optJSONObject(i) ?: continue
                    val prov = item.optString("provider")
                    if (prov != "imdb") extras.add("external id: ${prov} ${item.optString("entity")} = ${item.optString("id")}")
                }
            }
        }
        ai.optJSONObject("release")?.let { r ->
            r.optString("cut").takeIf { it.isNotBlank() && it != "null" }?.let { extras.add("cut: $it") }
            if (r.has("dual_audio") && !r.isNull("dual_audio")) extras.add("dual audio: ${r.optBoolean("dual_audio")}")
            r.optJSONArray("video")?.let { vids ->
                for (i in 0 until vids.length()) {
                    val v = vids.optJSONObject(i) ?: continue
                    val parts = mutableListOf<String>()
                    v.optString("codec").takeIf { it.isNotBlank() && it != "null" }?.let { parts.add(it) }
                    v.optString("profile").takeIf { it.isNotBlank() && it != "null" }?.let { parts.add(it) }
                    v.optString("resolution").takeIf { it.isNotBlank() && it != "null" }?.let { parts.add(it) }
                    v.optString("hdr").takeIf { it.isNotBlank() && it != "null" }?.let { parts.add(it) }
                    v.optString("source").takeIf { it.isNotBlank() && it != "null" }?.let { parts.add(it) }
                    if (v.optInt("width", 0) > 0 && v.optInt("height", 0) > 0) parts.add("${v.optInt("width")}×${v.optInt("height")}")
                    if (v.has("frame_rate") && !v.isNull("frame_rate")) parts.add("${v.optDouble("frame_rate")} fps")
                    if (parts.isNotEmpty()) extras.add("video track ${i + 1}: ${parts.joinToString(" · ")}")
                }
            }
            r.optJSONArray("audio")?.let { arr ->
                for (i in 0 until arr.length()) {
                    val a = arr.optJSONObject(i) ?: continue
                    val parts = mutableListOf<String>()
                    a.optString("codec").takeIf { it.isNotBlank() && it != "null" }?.let { parts.add(it) }
                    a.optString("channels").takeIf { it.isNotBlank() && it != "null" }?.let { parts.add(it) }
                    if (a.optBoolean("atmos", false)) parts.add("Atmos")
                    a.optString("lang_bcp47").takeIf { it.isNotBlank() && it != "null" }?.let { parts.add(it) }
                    if (parts.isNotEmpty()) extras.add("audio track ${i + 1}: ${parts.joinToString(" · ")}")
                }
            }
            r.optJSONArray("subtitles")?.let { arr ->
                for (i in 0 until arr.length()) {
                    val sub = arr.optJSONObject(i) ?: continue
                    val parts = mutableListOf<String>()
                    sub.optString("format").takeIf { it.isNotBlank() && it != "null" }?.let { parts.add(it) }
                    if (sub.optBoolean("forced", false)) parts.add("forced")
                    sub.optString("lang_bcp47").takeIf { it.isNotBlank() && it != "null" }?.let { parts.add(it) }
                    if (parts.isNotEmpty()) extras.add("subtitle track ${i + 1}: ${parts.joinToString(" · ")}")
                }
            }
        }
        ai.optJSONObject("confidence")?.let { c ->
            for (key in c.keys()) {
                c.optDouble(key, -1.0).takeIf { it >= 0 }?.let { extras.add("confidence $key: $it") }
            }
        }
        updated = updated.copy(aiExtras = extras, aiRawJson = aiMetaJson)

        val warningsArr = ai.optJSONArray("warnings")
        val warnings = if (warningsArr != null) {
            (0 until warningsArr.length()).mapNotNull { warningsArr.optString(it).takeIf { w -> w.isNotBlank() } }
        } else emptyList()
        updated = updated.copy(aiWarnings = warnings)
        return AiMergeResult(updated, count, warnings)
    }

    fun parseFloodWaitSeconds(error: MvException?): Int {
        if (error == null) return 0
        if (error.code != "FLOOD_WAIT" && !error.detail.contains("FLOOD_WAIT", ignoreCase = true)) return 0
        val match = Regex("""(?:FLOOD_WAIT[_:\s]*|wait\s+)(\d+)""", RegexOption.IGNORE_CASE).find(error.detail)
        return match?.groupValues?.get(1)?.toIntOrNull()?.coerceIn(5, 3600) ?: 60
    }

    fun buildSetupChecklist(
        hasIdentity: Boolean,
        backedUp: Boolean,
        hasTelegram: Boolean,
        hasMetadataChannel: Boolean,
        hasStorageChannel: Boolean,
        hasConfirmedChannel: Boolean,
        hasRelease: Boolean,
        onOpenIdentity: () -> Unit,
        onOpenTelegram: () -> Unit,
        onOpenChannels: () -> Unit,
        onOpenAddMedia: () -> Unit,
    ): List<ChecklistStep> = listOf(
        ChecklistStep(
            id = "identity",
            label = "Publisher identity",
            done = hasIdentity,
            detail = if (hasIdentity) "Ed25519 signing identity ready." else "Create or restore your signing key.",
            actionLabel = "Set up",
            onAction = onOpenIdentity,
        ),
        ChecklistStep(
            id = "backup",
            label = "Identity backup",
            done = hasIdentity && backedUp,
            detail = if (hasIdentity && backedUp) "Passphrase backup exported." else "Export an encrypted backup so you never lose signing control.",
            actionLabel = "Back up",
            onAction = onOpenIdentity,
        ),
        ChecklistStep(
            id = "telegram",
            label = "Telegram session",
            done = hasTelegram,
            detail = if (hasTelegram) "Connected to Telegram." else "Connect your Telegram account for channel uploads.",
            actionLabel = "Sign in",
            onAction = onOpenTelegram,
        ),
        ChecklistStep(
            id = "channels",
            label = "Storage & metadata channels",
            done = hasStorageChannel && hasMetadataChannel && hasConfirmedChannel,
            detail = when {
                !hasStorageChannel -> "Add at least one storage channel."
                !hasMetadataChannel -> "Add a metadata channel for signed catalog snapshots."
                !hasConfirmedChannel -> "Mark at least one storage channel as configured."
                else -> "Channels configured for catalog and replicas."
            },
            actionLabel = "Configure",
            onAction = onOpenChannels,
        ),
        ChecklistStep(
            id = "release",
            label = "First release",
            done = hasRelease,
            detail = if (hasRelease) "Media staged or published." else "Add a media file or folder to prepare your first release.",
            actionLabel = "Add media",
            onAction = onOpenAddMedia,
        ),
    )

    fun normalizePhoneNumber(raw: String): String {
        val trimmed = raw.trim()
        val hasPlus = trimmed.startsWith('+')
        val digits = trimmed.filter { it in '0'..'9' }
        return when {
            digits.isEmpty() -> ""
            hasPlus -> "+$digits"
            else -> digits
        }
    }

    fun isAiConfigured(configToml: String): Boolean {
        val enabled = ConfigSecretCodec.readTomlScalar(configToml, "enabled", "ai")?.toBooleanStrictOrNull() ?: false
        val model = ConfigSecretCodec.readTomlString(configToml, "model", "ai").orEmpty()
        val key = ConfigSecretCodec.readTomlString(configToml, "api_key", "ai").orEmpty()
        return enabled && model.isNotBlank() && key.isNotBlank()
    }

    fun isReleasePublished(
        jobs: List<JSONObject>,
        releaseStatus: String,
    ): Boolean {
        val st = releaseStatus.trim().lowercase()
        if (st == "active" || st == "published") return true
        return jobs.isNotEmpty() && jobs.all { it.optString("state") == "verified" }
    }

    /** Compact read-only summary shown before offline staging / publishing. */
    fun buildStageSummary(form: EditableMetaForm): String {
        val parts = mutableListOf<String>()
        val title = form.primaryTitle.value.trim().ifBlank { "Untitled" }
        val yearSuffix = form.year.value.trim().takeIf { it.isNotEmpty() }?.let { " ($it)" } ?: ""
        parts += "${form.kind.value.replaceFirstChar { it.uppercase() }}: $title$yearSuffix"
        if (form.kind.value != "movie") {
            val s = form.season.value.trim()
            val e = form.episode.value.trim()
            if (s.isNotEmpty() || e.isNotEmpty()) parts += "S${s.ifEmpty { "?" }}E${e.ifEmpty { "?" }}"
        }
        listOf(form.resolution.value, form.codec.value, form.hdr.value, form.source.value)
            .map { it.trim() }
            .filter { it.isNotEmpty() }
            .takeIf { it.isNotEmpty() }
            ?.let { parts += it.joinToString(" · ") }
        if (form.audioLangs.value.isNotBlank()) parts += "Audio: ${form.audioLangs.value.trim()}"
        if (form.subtitleLangs.value.isNotBlank()) parts += "Subs: ${form.subtitleLangs.value.trim()}"
        if (!form.aiRawJson.isNullOrBlank()) parts += "AI snapshot attached"
        return parts.joinToString(" • ")
    }

    /** Structured read-only rows for the AI evidence panel. */
    fun buildAiEvidenceRows(aiRawJson: String?): List<AiEvidenceRow> {
        val raw = aiRawJson?.trim().orEmpty()
        if (raw.isEmpty()) return emptyList()
        val ai = runCatching { JSONObject(raw) }.getOrNull() ?: return emptyList()
        val rows = mutableListOf<AiEvidenceRow>()
        ai.optString("kind").takeIf { it.isNotBlank() && it != "null" }?.let {
            rows += AiEvidenceRow("Identity", "Kind", it)
        }
        ai.optJSONObject("title")?.let { t ->
            t.optString("primary_title").takeIf { it.isNotBlank() && it != "null" }?.let {
                rows += AiEvidenceRow("Identity", "Primary title", it)
            }
            t.optString("original_title").takeIf { it.isNotBlank() && it != "null" }?.let {
                rows += AiEvidenceRow("Identity", "Original title", it)
            }
            if (t.has("year") && !t.isNull("year")) rows += AiEvidenceRow("Identity", "Year", t.optLong("year").toString())
            if (t.has("end_year") && !t.isNull("end_year")) rows += AiEvidenceRow("Identity", "End year", t.optLong("end_year").toString())
        }
        ai.optJSONObject("release")?.let { r ->
            r.optJSONArray("video")?.let { vids ->
                for (i in 0 until vids.length()) {
                    val v = vids.optJSONObject(i) ?: continue
                    val desc = listOfNotNull(
                        v.optString("codec").takeIf { it.isNotBlank() && it != "null" },
                        v.optString("profile").takeIf { it.isNotBlank() && it != "null" },
                        v.optString("resolution").takeIf { it.isNotBlank() && it != "null" },
                        v.optString("hdr").takeIf { it.isNotBlank() && it != "null" },
                        v.optString("source").takeIf { it.isNotBlank() && it != "null" },
                    ).joinToString(" · ")
                    if (desc.isNotEmpty()) rows += AiEvidenceRow("Tracks", "Video ${i + 1}", desc)
                }
            }
            r.optJSONArray("audio")?.let { arr ->
                for (i in 0 until arr.length()) {
                    val a = arr.optJSONObject(i) ?: continue
                    val desc = listOfNotNull(
                        a.optString("codec").takeIf { it.isNotBlank() && it != "null" },
                        a.optString("channels").takeIf { it.isNotBlank() && it != "null" },
                        "Atmos".takeIf { a.optBoolean("atmos", false) },
                        a.optString("lang_bcp47").takeIf { it.isNotBlank() && it != "null" },
                    ).joinToString(" · ")
                    if (desc.isNotEmpty()) rows += AiEvidenceRow("Tracks", "Audio ${i + 1}", desc)
                }
            }
            r.optJSONArray("subtitles")?.let { arr ->
                for (i in 0 until arr.length()) {
                    val s = arr.optJSONObject(i) ?: continue
                    val desc = listOfNotNull(
                        s.optString("format").takeIf { it.isNotBlank() && it != "null" },
                        "forced".takeIf { s.optBoolean("forced", false) },
                        s.optString("lang_bcp47").takeIf { it.isNotBlank() && it != "null" },
                    ).joinToString(" · ")
                    if (desc.isNotEmpty()) rows += AiEvidenceRow("Tracks", "Subtitle ${i + 1}", desc)
                }
            }
        }
        ai.optJSONObject("confidence")?.let { c ->
            c.keys().forEach { k ->
                val v = c.optDouble(k, -1.0)
                if (v >= 0.0) rows += AiEvidenceRow("Confidence", k, "%.2f".format(v))
            }
        }
        return rows
    }
}


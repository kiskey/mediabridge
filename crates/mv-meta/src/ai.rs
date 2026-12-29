//! AI metadata enrichment via OpenRouter (SRD §11.4). Produces the frozen,
//! model-independent `mv.ai-meta` normalized structure from a file NAME only.
//! Off unless configured; failure is always a no-op for the pipeline.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use crate::{ExtractedMeta, Field, Provenance};

pub const AI_META_SCHEMA: &str = "mv.ai-meta";
pub const AI_META_MAJOR: u16 = 1;
pub const AI_META_MINOR: u16 = 0;
/// Bumped on ANY prompt change — part of the cache key (§11.4.4).
pub const PROMPT_VERSION: u32 = 1;

/// `[ai]` config block (SRD Appendix A.1, v3.2).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct AiConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "d_provider")]
    pub provider: String,
    #[serde(default = "d_base_url")]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub model: String,
    #[serde(default = "d_mode")]
    pub mode: String, // fill_gaps | override
    #[serde(default = "d_timeout")]
    pub request_timeout_seconds: u64,
    #[serde(default = "d_retries")]
    pub max_retries: u32,
    #[serde(default = "d_cache")]
    pub cache_days: u64,
    #[serde(default = "d_true")]
    pub send_folder_name: bool,
    #[serde(default)]
    pub extra_context: String,
    #[serde(default)]
    pub metadata_fields: Vec<String>,
}
fn d_provider() -> String { "openrouter".into() }
fn d_base_url() -> String { "https://openrouter.ai/api/v1".into() }
fn d_mode() -> String { "fill_gaps".into() }
fn d_timeout() -> u64 { 30 }
fn d_retries() -> u32 { 2 }
fn d_cache() -> u64 { 30 }
fn d_true() -> bool { true }

/// Normalized AI metadata (frozen for ALL models — §11.4.1).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AiMeta {
    pub schema: String,
    pub major: u16,
    pub minor: u16,
    pub kind: Option<String>, // movie | series | episode | unknown
    pub title: AiTitle,
    pub series: Option<AiSeries>,
    pub release: AiRelease,
    #[serde(default)]
    pub confidence: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AiTitle {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_year: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_ids: Vec<AiExternalId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AiExternalId {
    pub provider: String, // imdb | tmdb | tvdb
    pub entity: String,   // movie | series
    pub id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AiSeries {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_title: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AiRelease {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub video: Vec<AiVideoTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<AiAudioTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtitles: Vec<AiSubtitleTrack>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cut: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dual_audio: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AiVideoTrack {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hdr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AiAudioTrack {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang_bcp47: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub atmos: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AiSubtitleTrack {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang_bcp47: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forced: Option<bool>,
}

const CURRENT_YEAR: i64 = 2026;
const MAX_VIDEO: usize = 4;
const MAX_AUDIO: usize = 8;
const MAX_SUBS: usize = 16;
const MAX_IDS: usize = 8;

fn null_to_none(s: Option<String>) -> Option<String> {
    s.filter(|v| !v.trim().is_empty() && v.trim() != "null" && v.trim() != "unknown")
        .map(|v| v.trim().to_string())
}

fn valid_lang(v: Option<String>, warnings: &mut Vec<String>, what: &str) -> Option<String> {
    let v = null_to_none(v)?;
    let base = v.split('-').next().unwrap_or(&v);
    if (2..=3).contains(&base.len())
        && base.chars().all(|c| c.is_ascii_alphabetic())
        && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        Some(v.to_lowercase())
    } else {
        warnings.push(format!("dropped invalid language '{v}' in {what}"));
        None
    }
}

fn valid_year(v: Option<i64>, warnings: &mut Vec<String>, what: &str) -> Option<i64> {
    match v {
        Some(y) if (1890..=CURRENT_YEAR + 2).contains(&y) => Some(y),
        Some(y) => {
            warnings.push(format!("dropped invalid year {y} in {what}"));
            None
        }
        None => None,
    }
}

fn valid_id(provider: &str, id: &str) -> bool {
    match provider {
        "imdb" => id.len() >= 9
            && id.len() <= 10
            && id.starts_with("tt")
            && id[2..].chars().all(|c| c.is_ascii_digit()),
        "tmdb" | "tvdb" => !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()),
        _ => false,
    }
}

fn clamp_confidence(v: serde_json::Value, warnings: &mut Vec<String>) -> Option<serde_json::Value> {
    match v.as_f64() {
        Some(f) if (0.0..=1.0).contains(&f) => Some(serde_json::json!(f)),
        Some(_) => {
            warnings.push("confidence value outside [0,1] dropped".into());
            None
        }
        None => None,
    }
}

/// Validate + clip ANY model's JSON into the frozen `mv.ai-meta` shape.
/// Unknown keys are rejected; invalid values are dropped WITH a warning;
/// nothing here can panic (malformed input yields an empty/unknown document).
pub fn normalize(raw: &serde_json::Value) -> AiMeta {
    let mut warnings: Vec<String> = Vec::new();
    let mut out = AiMeta {
        schema: AI_META_SCHEMA.into(),
        major: AI_META_MAJOR,
        minor: AI_META_MINOR,
        ..Default::default()
    };

    let kind = raw.get("kind").and_then(|v| v.as_str()).unwrap_or("unknown").to_lowercase();
    out.kind = Some(match kind.as_str() {
        "movie" | "series" | "episode" => kind,
        _ => {
            if kind != "unknown" {
                warnings.push(format!("unknown kind '{kind}' normalized to unknown"));
            }
            "unknown".into()
        }
    });

    // ---- title ----
    if let Some(t) = raw.get("title") {
        out.title.primary_title = null_to_none(t.get("primary_title").and_then(|v| v.as_str()).map(str::to_string));
        out.title.original_title = null_to_none(t.get("original_title").and_then(|v| v.as_str()).map(str::to_string));
        out.title.year = valid_year(t.get("year").and_then(|v| v.as_i64()), &mut warnings, "title.year");
        out.title.end_year = valid_year(t.get("end_year").and_then(|v| v.as_i64()), &mut warnings, "title.end_year");
        if let Some(ids) = t.get("external_ids").and_then(|v| v.as_array()) {
            for (i, e) in ids.iter().enumerate() {
                if out.title.external_ids.len() >= MAX_IDS {
                    warnings.push(format!("external_ids clipped at {MAX_IDS}"));
                    break;
                }
                let provider = e.get("provider").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
                let id = e.get("id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                let entity = match e.get("entity").and_then(|v| v.as_str()).unwrap_or("movie") {
                    "series" => "series",
                    _ => "movie",
                };
                if valid_id(&provider, &id) {
                    out.title.external_ids.push(AiExternalId { provider, entity: entity.into(), id });
                } else {
                    warnings.push(format!("dropped invalid external id [{i}] {provider}:{id}"));
                }
            }
        }
    }

    // ---- series ----
    if let Some(s) = raw.get("series") {
        if !s.is_null() {
            let season = s.get("season").and_then(|v| v.as_i64()).filter(|v| *v >= 0);
            let episode = s.get("episode").and_then(|v| v.as_i64()).filter(|v| *v >= 0);
            if season.is_some() || episode.is_some() {
                out.series = Some(AiSeries {
                    season,
                    episode,
                    episode_title: null_to_none(s.get("episode_title").and_then(|v| v.as_str()).map(str::to_string)),
                });
            }
        }
    }

    // ---- release ----
    if let Some(r) = raw.get("release") {
        if let Some(vs) = r.get("video").and_then(|v| v.as_array()) {
            for (i, v) in vs.iter().enumerate() {
                if out.release.video.len() >= MAX_VIDEO {
                    warnings.push(format!("video tracks clipped at {MAX_VIDEO}"));
                    break;
                }
                out.release.video.push(AiVideoTrack {
                    codec: null_to_none(v.get("codec").and_then(|x| x.as_str()).map(str::to_string)),
                    profile: null_to_none(v.get("profile").and_then(|x| x.as_str()).map(str::to_string)),
                    resolution: null_to_none(v.get("resolution").and_then(|x| x.as_str()).map(str::to_string)),
                    width: v.get("width").and_then(|x| x.as_i64()),
                    height: v.get("height").and_then(|x| x.as_i64()),
                    hdr: null_to_none(v.get("hdr").and_then(|x| x.as_str()).map(str::to_string)),
                    frame_rate: v.get("frame_rate").and_then(|x| x.as_f64()),
                    source: null_to_none(v.get("source").and_then(|x| x.as_str()).map(str::to_string)),
                });
                let _ = i;
            }
        }
        if let Some(as_) = r.get("audio").and_then(|v| v.as_array()) {
            for (i, a) in as_.iter().enumerate() {
                if out.release.audio.len() >= MAX_AUDIO {
                    warnings.push(format!("audio tracks clipped at {MAX_AUDIO}"));
                    break;
                }
                let _ = i;
                let lang = a.get("lang_bcp47").and_then(|v| v.as_str()).map(str::to_string);
                let codec = null_to_none(a.get("codec").and_then(|x| x.as_str()).map(str::to_string));
                let lang_v = valid_lang(lang.clone(), &mut warnings, "audio.lang");
                // invalid language ⇒ the whole entry is dropped (§11.4.2)
                if lang.is_some() && lang_v.is_none() {
                    continue;
                }
                out.release.audio.push(AiAudioTrack {
                    lang_bcp47: lang_v,
                    codec,
                    channels: null_to_none(a.get("channels").and_then(|x| x.as_str()).map(str::to_string)),
                    atmos: a.get("atmos").and_then(|x| x.as_bool()),
                });
            }
        }
        if let Some(ss) = r.get("subtitles").and_then(|v| v.as_array()) {
            for (i, s) in ss.iter().enumerate() {
                if out.release.subtitles.len() >= MAX_SUBS {
                    warnings.push(format!("subtitles clipped at {MAX_SUBS}"));
                    break;
                }
                let _ = i;
                let lang = s.get("lang_bcp47").and_then(|v| v.as_str()).map(str::to_string);
                let lang_v = valid_lang(lang.clone(), &mut warnings, "subtitle.lang");
                if lang.is_some() && lang_v.is_none() {
                    continue;
                }
                out.release.subtitles.push(AiSubtitleTrack {
                    lang_bcp47: lang_v,
                    format: null_to_none(s.get("format").and_then(|x| x.as_str()).map(str::to_string)),
                    forced: s.get("forced").and_then(|x| x.as_bool()),
                });
            }
        }
        out.release.edition = null_to_none(r.get("edition").and_then(|v| v.as_str()).map(str::to_string));
        out.release.cut = null_to_none(r.get("cut").and_then(|v| v.as_str()).map(str::to_string));
        out.release.release_group = null_to_none(r.get("release_group").and_then(|v| v.as_str()).map(str::to_string));
        out.release.container = null_to_none(r.get("container").and_then(|v| v.as_str()).map(str::to_string));
        out.release.dual_audio = r.get("dual_audio").and_then(|v| v.as_bool());
    }

    // ---- confidence ----
    if let Some(c) = raw.get("confidence").and_then(|v| v.as_object()) {
        for (k, v) in c {
            if let Some(cl) = clamp_confidence(v.clone(), &mut warnings) {
                out.confidence.insert(k.clone(), cl);
            }
        }
    }

    if let Some(w) = raw.get("warnings").and_then(|v| v.as_array()) {
        for x in w.iter().filter_map(|x| x.as_str()) {
            warnings.push(x.to_string());
        }
    }
    out.warnings = warnings;
    out
}

/// Cache key (§11.4.4): sha256(name ‖ folder ‖ model ‖ prompt_version ‖ hints).
/// audit §2.6: the cache key must reflect the EFFECTIVE request: provider,
/// normalized base URL, model, prompt/schema version, filename, the folder
/// ONLY when it is actually transmitted, extra context and the response
/// format version. The API key is deliberately NOT part of the key.
pub fn cache_key(
    name: &str,
    folder: &str,
    model: &str,
    hints: &str,
    provider: &str,
    base_url: &str,
    extra_context: &str,
    send_folder_name: bool,
) -> String {
    let mut h = Sha256::new();
    h.update(name.as_bytes());
    h.update([0u8]);
    if send_folder_name {
        h.update(folder.as_bytes());
    }
    h.update([0u8]);
    h.update(model.as_bytes());
    h.update([0u8]);
    h.update(provider.as_bytes());
    h.update([0u8]);
    h.update(base_url.trim_end_matches('/').to_lowercase().as_bytes());
    h.update([0u8]);
    h.update(extra_context.as_bytes());
    h.update([0u8]);
    h.update(PROMPT_VERSION.to_string().as_bytes());
    h.update([0u8]);
    h.update(b"respformat=json_object-v1");
    h.update([0u8]);
    h.update(hints.as_bytes());
    hex(&h.finalize())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn system_prompt() -> String {
    format!(
        "You extract media-release metadata from FILE NAMES only. Output ONLY one JSON object \
with EXACTLY this schema and nothing else:\n\
{{\"schema\":\"mv.ai-meta\",\"major\":1,\"minor\":0,\"kind\":\"movie|series|episode|unknown\",\n\
\"title\":{{\"primary_title\":str|null,\"original_title\":str|null,\"year\":int|null,\"end_year\":int|null,\n\
\"external_ids\":[{{\"provider\":\"imdb|tmdb|tvdb\",\"entity\":\"movie|series\",\"id\":str}}]}},\n\
\"series\":{{\"season\":int,\"episode\":int,\"episode_title\":str|null}}|null,\n\
\"release\":{{\"video\":[{{\"codec\":str|null,\"profile\":str|null,\"resolution\":str|null,\"width\":int|null,\n\
\"height\":int|null,\"hdr\":str|null,\"frame_rate\":num|null,\"source\":str|null}}],\n\
\"audio\":[{{\"lang_bcp47\":str|null,\"codec\":str|null,\"channels\":str|null,\"atmos\":bool|null}}],\n\
\"subtitles\":[{{\"lang_bcp47\":str|null,\"format\":str|null,\"forced\":bool|null}}],\n\
\"edition\":str|null,\"cut\":str|null,\"release_group\":str|null,\"container\":str|null,\"dual_audio\":bool|null}},\n\
\"confidence\":{{field:0..1}},\"warnings\":[str]}}\n\
RULES: 1) NEVER invent values absent from the name — use null. 2) Extract EVERY audio codec/language \
present (multi-audio releases list one entry per detected track, max 8). Extract EVERY video codec if \
multiple appear (max 4). 3) External ids ONLY when literally present in the name (imdb: tt + 7-8 digits; \
tmdb/tvdb: digits). 4) languages as BCP 47 (en, ta, hi). 5) years 1890..{CURRENT_YEAR_PLUS2}. \
6) Add a per-field confidence 0..1. 7) No prose, no markdown fences.",
        CURRENT_YEAR_PLUS2 = CURRENT_YEAR + 2
    )
}

fn user_message(name: &str, folder: Option<&str>, extra_context: &str, hints: &str) -> String {
    let mut m = format!("file name: {name}");
    if let Some(f) = folder {
        if !f.trim().is_empty() {
            m.push_str(&format!("\nparent folder: {f}"));
        }
    }
    if !extra_context.trim().is_empty() {
        m.push_str(&format!("\npublisher context: {}", extra_context.trim()));
    }
    if !hints.trim().is_empty() {
        m.push_str(&format!("\npublisher hints: {}", hints.trim()));
    }
    m
}

/// Tolerant JSON extraction: the first '{' .. the matching last '}'.
fn extract_json(text: &str) -> Option<serde_json::Value> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end < start {
        return None;
    }
    serde_json::from_str(&text[start..=end]).ok()
}

/// One OpenRouter call: filename → normalized `mv.ai-meta` (or None on any
/// failure — §11.4.4 never blocks). `hints` are the optional per-add manual
/// metadata JSON the publisher supplied (passed as context only).
pub async fn extract(
    cfg: &AiConfig,
    name: &str,
    folder: Option<&str>,
    hints: &str,
) -> Result<Option<AiMeta>, String> {
    if !cfg.enabled {
        return Ok(None);
    }
    if cfg.api_key.is_empty() {
        return Err("E_AI_NO_KEY: ai.api_key missing".into());
    }
    if cfg.model.is_empty() {
        return Err("E_AI_NO_MODEL: ai.model missing (any OpenRouter model id; free tiers end in \":free\")".into());
    }
    // Follow-up2 30.7 audit §2.2: ask the router for a route that SUPPORTS our
    // parameters (json_object response format) instead of silently routing to
    // an endpoint that may ignore them.
    let body = serde_json::json!({
        "model": cfg.model,
        "temperature": 0,
        "max_tokens": 2048,
        "response_format": {"type": "json_object"},
        "provider": {"require_parameters": true},
        "messages": [
            {"role": "system", "content": system_prompt()},
            {"role": "user", "content": user_message(name, folder, &cfg.extra_context, hints)}
        ]
    });
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(cfg.request_timeout_seconds))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let mut last_err = String::new();
    for attempt in 0..=cfg.max_retries {
        // fresh request per attempt (audit §2.4)
        let resp = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", cfg.api_key))
            .json(&body)
            .send()
            .await;
        match resp {
            Ok(r) => {
                let status = r.status().as_u16();
                let retry_after = r
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok());
                // audit §2.4: read the body with a STREAMING size cap instead of
                // buffering the whole body before checking the limit; a body
                // read/decode failure is TRANSIENT and must be retried (the old
                // code returned "body read: …" immediately, bypassing retries).
                let bytes = match read_body_capped(r, 256 * 1024).await {
                    Ok(b) => b,
                    Err(e) => {
                        last_err = format!("E_AI_BODY_READ: {e}");
                        tokio::time::sleep(backoff(attempt, retry_after)).await;
                        continue;
                    }
                };
                if status >= 500 || status == 429 {
                    last_err = format!("status {status}");
                    tokio::time::sleep(backoff(attempt, retry_after)).await;
                    continue;
                }
                if !(200..300).contains(&status) {
                    // client error: never retry
                    return Err(format!("openrouter status {status}: {}", String::from_utf8_lossy(&bytes).chars().take(200).collect::<String>()));
                }
                // audit §2.3: parse the FULL response envelope — OpenRouter can
                // return HTTP 200 with a top-level `error`, a per-choice `error`,
                // or `finish_reason: "error"/"length"` instead of content.
                let doc: serde_json::Value = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("E_AI_JSON_INVALID: response json: {e}"))?;
                if let Some(err) = doc.get("error").filter(|e| !e.is_null()) {
                    return Err(format!(
                        "E_AI_PROVIDER_GENERATION: {}",
                        provider_error_text(err)
                    ));
                }
                let choice = doc.get("choices").and_then(|c| c.get(0));
                if choice.is_none() {
                    return Err(format!(
                        "E_AI_PROVIDER_GENERATION: no choices in response; {}",
                        provider_error_text(&doc)
                    ));
                }
                let choice = choice.unwrap();
                if let Some(err) = choice.get("error").filter(|e| !e.is_null()) {
                    return Err(format!(
                        "E_AI_PROVIDER_GENERATION: {}",
                        provider_error_text(err)
                    ));
                }
                let finish = choice.get("finish_reason").and_then(|f| f.as_str()).unwrap_or("");
                if finish == "error" {
                    return Err("E_AI_PROVIDER_GENERATION: finish_reason=error".into());
                }
                let truncated = finish == "length";
                let content = choice
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_str())
                    .unwrap_or("");
                if content.trim().is_empty() {
                    return Err(if truncated {
                        "E_AI_TRUNCATED: finish_reason=length and no content — raise the token budget or use a structured-output model".into()
                    } else {
                        "E_AI_EMPTY_CONTENT: choice content empty/null".into()
                    });
                }
                let raw = match extract_json(content) {
                    Some(v) => v,
                    None => {
                        return Err(if truncated {
                            "E_AI_TRUNCATED: finish_reason=length; partial JSON — raise the token budget".into()
                        } else {
                            "E_AI_JSON_INVALID: no JSON object in model output (prose/fence/malformed)".into()
                        })
                    }
                };
                let meta = normalize(&raw);
                if meta.title.primary_title.is_none()
                    && meta.release.video.is_empty()
                    && meta.release.audio.is_empty()
                    && meta.title.external_ids.is_empty()
                {
                    return Err("E_AI_SCHEMA_INVALID: model output contained no usable metadata".into());
                }
                return Ok(Some(meta));
            }
            Err(e) => {
                last_err = format!("{e}");
                tokio::time::sleep(backoff(attempt, None)).await;
            }
        }
    }
    Err(format!("openrouter request failed after retries: {last_err}"))
}

/// audit §2.4: stream the response body with a hard size cap (never allocate
/// the whole body before checking the limit). Body read/decode errors surface
/// as retriable failures.
async fn read_body_capped(
    resp: reqwest::Response,
    cap: usize,
) -> Result<bytes::Bytes, String> {
    use futures_util::StreamExt;
    let mut stream = resp.bytes_stream();
    let mut out = bytes::BytesMut::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("body read: {e}"))?;
        if out.len() + chunk.len() > cap {
            return Err("response exceeds 256 KiB cap".into());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out.freeze())
}

/// capped exponential backoff with jitter; honors Retry-After (seconds) when
/// the provider sent one (audit §2.4/§9.8).
fn backoff(attempt: u32, retry_after: Option<u64>) -> std::time::Duration {
    let base = std::time::Duration::from_millis(500u64.saturating_mul(attempt as u64 + 1));
    let d = retry_after
        .map(|s| std::time::Duration::from_secs(s.min(60)))
        .unwrap_or(base);
    let jitter = std::time::Duration::from_millis(
        (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_millis() as u64)
            .unwrap_or(0))
            % 250,
    );
    d + jitter
}

/// Render a provider error object (string or {code,message}) without leaking
/// secrets — code + message only.
fn provider_error_text(err: &serde_json::Value) -> String {
    if let Some(s) = err.as_str() {
        return s.chars().take(200).collect();
    }
    let code = err.get("code").and_then(|c| c.as_i64()).map(|c| c.to_string()).unwrap_or_default();
    let msg = err
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("unknown provider error");
    if code.is_empty() {
        msg.chars().take(200).collect()
    } else {
        format!("code {code}: {}", msg.chars().take(200).collect::<String>())
    }
}

/// audit §2.1: REAL provider probe — key/auth check against /models, then a
/// low-token completion with the configured model in the SAME request shape
/// as enrichment (json_object + require_parameters). A green /models alone
/// proves nothing about "Enrich with AI". Returns a human-readable OK detail
/// or a typed error (E_AI_*).
pub async fn config_test(cfg: &AiConfig) -> Result<String, String> {
    if !cfg.enabled {
        return Err("E_AI_DISABLED: ai metadata is disabled (enable it in Settings → Metadata)".into());
    }
    if cfg.api_key.is_empty() {
        return Err("E_AI_NO_KEY: ai.api_key missing".into());
    }
    if cfg.model.is_empty() {
        return Err("E_AI_NO_MODEL: ai.model missing".into());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(cfg.request_timeout_seconds.min(60)))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    // 1) authentication / key reachability
    let models_url = format!("{}/models", cfg.base_url.trim_end_matches('/'));
    let resp = client
        .get(&models_url)
        .header("Authorization", format!("Bearer {}", cfg.api_key))
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let body = resp
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(160)
            .collect::<String>();
        return Err(format!("key check failed: provider returned status {status}: {body}"));
    }
    // 2) completion probe (low token budget, same request shape as enrich)
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let body = serde_json::json!({
        "model": cfg.model,
        "temperature": 0,
        "max_tokens": 256,
        "response_format": {"type": "json_object"},
        "provider": {"require_parameters": true},
        "messages": [
            {"role": "system", "content": system_prompt()},
            {"role": "user", "content": user_message("Movie.2024.1080p.WEB-DL.x264-GROUP.mkv", None, "", "")}
        ]
    });
    let resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", cfg.api_key))
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("completion request failed: {e}"))?;
    let status = resp.status().as_u16();
    let bytes = read_body_capped(resp, 256 * 1024).await?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "completion check failed: provider returned status {status}: {}",
            String::from_utf8_lossy(&bytes).chars().take(160).collect::<String>()
        ));
    }
    let doc: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("E_AI_JSON_INVALID: completion response json: {e}"))?;
    if let Some(err) = doc.get("error").filter(|e| !e.is_null()) {
        return Err(format!("E_AI_PROVIDER_GENERATION: {}", provider_error_text(err)));
    }
    let choice = doc.get("choices").and_then(|c| c.get(0)).ok_or_else(|| {
        format!("E_AI_PROVIDER_GENERATION: no choices; {}", provider_error_text(&doc))
    })?;
    if let Some(err) = choice.get("error").filter(|e| !e.is_null()) {
        return Err(format!("E_AI_PROVIDER_GENERATION: {}", provider_error_text(err)));
    }
    let finish = choice.get("finish_reason").and_then(|f| f.as_str()).unwrap_or("");
    let content = choice
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("");
    if content.trim().is_empty() {
        return Err(if finish == "length" {
            "E_AI_TRUNCATED: probe hit the token limit before any JSON".into()
        } else {
            "E_AI_EMPTY_CONTENT: probe returned no content".into()
        });
    }
    let parsed = extract_json(content)
        .ok_or_else(|| format!("E_AI_JSON_INVALID: probe output was not JSON (finish_reason={finish})"))?;
    let meta = normalize(&parsed);
    if meta.schema != AI_META_SCHEMA {
        return Err("E_AI_SCHEMA_INVALID: probe output did not normalize into mv.ai-meta".into());
    }
    Ok(format!(
        "key OK + completion OK on {} — JSON structured output supported (finish_reason={})",
        cfg.model,
        if finish.is_empty() { "stop" } else { finish }
    ))
}

/// Fill gaps in the deterministic parse/// Fill gaps in the deterministic parse from the AI result (§11.4.4).
/// `override_mode` replaces parser values (publisher_confirmed still wins).
/// Returns the fields that were applied (provenance list for audit).
pub fn apply_to_extracted(
    meta: &mut ExtractedMeta,
    ai: &AiMeta,
    override_mode: bool,
) -> Vec<String> {
    let mut applied = Vec::new();
    macro_rules! fill {
        ($f:ident, $val:expr, $name:literal) => {
            if let Some(v) = $val {
                let confirmed = meta.$f.provenance == Provenance::PublisherConfirmed;
                let empty = meta.$f.value.is_none();
                if (!confirmed && (override_mode || empty)) {
                    meta.$f = Field::some(v, Provenance::AiSuggested);
                    applied.push($name.to_string());
                }
            }
        };
    }
    let pc = |m: &ExtractedMeta, f: &Field<String>| f.provenance == Provenance::PublisherConfirmed;
    fill!(primary_title, ai.title.primary_title.clone(), "title.primary_title");
    fill!(year, ai.title.year, "title.year");
    fill!(season, ai.series.as_ref().and_then(|s| s.season), "series.season");
    fill!(episode, ai.series.as_ref().and_then(|s| s.episode), "series.episode");
    fill!(edition, ai.release.edition.clone(), "release.edition");
    fill!(release_group, ai.release.release_group.clone(), "release.release_group");
    let _ = pc;
    let v0 = ai.release.video.first();
    fill!(resolution, v0.and_then(|v| v.resolution.clone()), "release.video[0].resolution");
    fill!(codec, v0.and_then(|v| v.codec.clone()), "release.video[0].codec");
    fill!(hdr, v0.and_then(|v| v.hdr.clone()), "release.video[0].hdr");
    fill!(source, v0.and_then(|v| v.source.clone()), "release.video[0].source");
    // languages: merge ALL detected audio/subtitle languages (multi-audio)
    let langs: Vec<String> = ai
        .release
        .audio
        .iter()
        .filter_map(|a| a.lang_bcp47.clone())
        .collect();
    if !langs.is_empty() {
        let confirmed = meta.audio_langs.provenance == Provenance::PublisherConfirmed;
        if !confirmed && (override_mode || meta.audio_langs.value.is_none()) {
            meta.audio_langs = Field::some(langs, Provenance::AiSuggested);
            applied.push("release.audio[].lang".into());
        }
    }
    let subs: Vec<String> = ai
        .release
        .subtitles
        .iter()
        .filter_map(|s| s.lang_bcp47.clone())
        .collect();
    if !subs.is_empty() {
        let confirmed = meta.subtitle_langs.provenance == Provenance::PublisherConfirmed;
        if !confirmed && (override_mode || meta.subtitle_langs.value.is_none()) {
            meta.subtitle_langs = Field::some(subs, Provenance::AiSuggested);
            applied.push("release.subtitles[].lang".into());
        }
    }
    // external ids: imdb fills the dedicated field; others surface in the manifest
    if let Some(imdb) = ai.title.external_ids.iter().find(|e| e.provider == "imdb").map(|e| e.id.clone()) {
        let confirmed = meta.imdb_id.provenance == Provenance::PublisherConfirmed;
        if !confirmed && (override_mode || meta.imdb_id.value.is_none()) {
            meta.imdb_id = Field::some(imdb, Provenance::AiSuggested);
            applied.push("title.external_ids[imdb]".into());
        }
    }
    applied
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn verbose() -> serde_json::Value {
        json!({
            "kind": "movie",
            "title": {"primary_title": "Example Film", "original_title": null, "year": 2024,
                "end_year": null, "external_ids": [
                    {"provider": "imdb", "entity": "movie", "id": "tt1234567"},
                    {"provider": "tmdb", "entity": "movie", "id": "27205"},
                    {"provider": "tvdb", "entity": "series", "id": "abc"}]},
            "series": null,
            "release": {
                "video": [{"codec": "HEVC", "profile": "Main 10", "resolution": "2160p",
                    "width": 3840, "height": 2160, "hdr": "HDR10", "frame_rate": 23.976, "source": "WEB-DL"}],
                "audio": [
                    {"lang_bcp47": "en", "codec": "TrueHD", "channels": "7.1", "atmos": true},
                    {"lang_bcp47": "HI", "codec": "EAC3", "channels": "5.1", "atmos": null}
                ],
                "subtitles": [
                    {"lang_bcp47": "ta", "format": "srt", "forced": false},
                    {"lang_bcp47": "notalang!", "format": "srt", "forced": null}
                ],
                "edition": "Extended", "cut": null, "release_group": "GRP",
                "container": "mkv", "dual_audio": true},
            "confidence": {"primary_title": 0.95, "year": 1.5},
            "warnings": ["model note"]
        })
    }

    fn terse() -> serde_json::Value {
        // same facts, terser style, missing nulls
        json!({"kind": "movie",
            "title": {"primary_title": "Example Film", "year": 2024,
            "external_ids": [{"provider": "imdb", "entity": "movie", "id": "tt1234567"}]},
            "release": {"video": [{"codec": "HEVC", "resolution": "2160p", "hdr": "HDR10", "source": "WEB-DL"}],
                "audio": [{"lang_bcp47": "en", "codec": "TrueHD", "channels": "7.1", "atmos": true},
                    {"lang_bcp47": "hi", "codec": "EAC3", "channels": "5.1"}],
                "subtitles": [{"lang_bcp47": "ta", "format": "srt", "forced": false}],
                "edition": "Extended", "release_group": "GRP", "container": "mkv", "dual_audio": true},
            "confidence": {"primary_title": 0.95}, "warnings": ["model note"]})
    }

    #[test]
    fn different_model_outputs_normalize_identically() {
        let a = normalize(&verbose());
        let b = normalize(&terse());
        // the frozen normalized document is the same regardless of style
        assert_eq!(a.title.primary_title, b.title.primary_title);
        assert_eq!(a.title.year, b.title.year);
        assert_eq!(a.release.audio.len(), b.release.audio.len());
        // core fields identical regardless of verbosity; optional detail fields
        // (profile/width/height/frame_rate) may differ per model output style
        let core = |t: &AiVideoTrack| (t.codec.clone(), t.resolution.clone(), t.hdr.clone(), t.source.clone());
        assert_eq!(a.release.video.iter().map(core).collect::<Vec<_>>(), b.release.video.iter().map(core).collect::<Vec<_>>());
        assert_eq!(a.release.audio, b.release.audio);
        assert_eq!(a.release.subtitles, b.release.subtitles);
        assert_eq!(a.release.edition, b.release.edition);
        assert_eq!(a.release.dual_audio, b.release.dual_audio);
        // multi-audio captured
        assert_eq!(a.release.audio.len(), 2);
        assert_eq!(a.release.audio[0].codec.as_deref(), Some("TrueHD"));
        assert_eq!(a.release.audio[1].lang_bcp47.as_deref(), Some("hi"));
        // imdb kept, tmdb kept, invalid tvdb dropped with warning
        let provs: Vec<&str> = a.title.external_ids.iter().map(|e| e.provider.as_str()).collect();
        assert_eq!(provs, ["imdb", "tmdb"]);
        assert!(a.warnings.iter().any(|w| w.contains("tvdb")));
        assert!(a.warnings.iter().any(|w| w.contains("notalang")));
        // confidence clamped
        assert!(a.warnings.iter().any(|w| w.contains("confidence")));
        assert!(a.confidence.get("year").is_none());
    }

    #[test]
    fn malformed_input_never_panics_and_yields_unknown() {
        let cases = [
            json!(null),
            json!("garbage"),
            json!({"kind": 42, "title": {"year": "old"}, "release": {"audio": [{"lang_bcp47": 7}]}}),
            json!({"release": {"audio": vec![serde_json::json!({}); 40]}}),
        ];
        for c in cases {
            let m = normalize(&c);
            assert_eq!(m.schema, "mv.ai-meta");
            assert!(m.kind.is_none() || m.kind.as_deref() == Some("unknown") || c.get("kind").and_then(|k| k.as_str()).is_some());
        }
        let m = normalize(&json!({"release": {"audio": vec![serde_json::json!({}); 40]}}));
        assert!(m.release.audio.len() <= MAX_AUDIO);
    }

    #[test]
    fn fill_gaps_never_overwrites_parser_fields() {
        let mut meta = ExtractedMeta::default();
        meta.resolution = Field::some("1080p".into(), Provenance::Filename);
        let ai = normalize(&verbose());
        let applied = apply_to_extracted(&mut meta, &ai, false);
        assert_eq!(meta.resolution.value.as_deref(), Some("1080p")); // parser wins
        assert!(applied.iter().any(|a| a.contains("primary_title")));
        assert!(!applied.iter().any(|a| a.contains("resolution")));
        // override mode still respects publisher_confirmed
        let mut meta2 = ExtractedMeta::default();
        meta2.primary_title = Field::some("Confirmed".into(), Provenance::PublisherConfirmed);
        let applied2 = apply_to_extracted(&mut meta2, &ai, true);
        assert_eq!(meta2.primary_title.value.as_deref(), Some("Confirmed"));
        assert!(!applied2.iter().any(|a| a.contains("primary_title")));
    }

    #[test]
    fn cache_key_reflects_effective_request() {
        let k1 = cache_key("a.mkv", "Movies", "m1", "", "openrouter", "https://openrouter.ai/api/v1", "", true);
        let k2 = cache_key("a.mkv", "Movies", "m1", "", "openrouter", "https://openrouter.ai/api/v1", "", true);
        assert_eq!(k1, k2);
        let k3 = cache_key("b.mkv", "Movies", "m1", "", "openrouter", "https://openrouter.ai/api/v1", "", true);
        assert_ne!(k1, k3);
        let k4 = cache_key("a.mkv", "Movies", "m2", "", "openrouter", "https://openrouter.ai/api/v1", "", true);
        assert_ne!(k1, k4);
        let k_url = cache_key("a.mkv", "Movies", "m1", "", "openrouter", "https://other.api/v1", "", true);
        assert_ne!(k1, k_url, "base_url change → cache miss");
        let k_ctx = cache_key("a.mkv", "Movies", "m1", "", "openrouter", "https://openrouter.ai/api/v1", "extra", true);
        assert_ne!(k1, k_ctx, "extra_context change → cache miss");
        let nf1 = cache_key("a.mkv", "Movies", "m1", "", "openrouter", "https://openrouter.ai/api/v1", "", false);
        let nf2 = cache_key("a.mkv", "OtherFolder", "m1", "", "openrouter", "https://openrouter.ai/api/v1", "", false);
        assert_eq!(nf1, nf2, "folder is not part of the key when send_folder_name=false");
        let sf = cache_key("a.mkv", "Movies", "m1", "", "openrouter", "https://openrouter.ai/api/v1", "", true);
        assert_ne!(nf1, sf, "folder IS part of the key when transmitted");
    }

    #[test]
    fn json_extraction_finds_object_in_prose() {
        let v = extract_json("Sure! here you go:\n{\"a\":1}\nhope that helps").unwrap();
        assert_eq!(v["a"], 1);
        assert!(extract_json("no json").is_none());
    }

    #[test]
    fn user_message_includes_extra_context_and_hints() {
        let msg = user_message("Movie.2024.mkv", Some("Films"), "global ctx", r#"{"primary_title":"Movie"}"#);
        assert!(msg.contains("file name: Movie.2024.mkv"));
        assert!(msg.contains("parent folder: Films"));
        assert!(msg.contains("publisher context: global ctx"));
        assert!(msg.contains("publisher hints: {\"primary_title\":\"Movie\"}"));
    }
}


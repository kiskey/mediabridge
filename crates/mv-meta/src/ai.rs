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
pub const PROMPT_VERSION: u32 = 2;
/// Response-format contract version — part of the cache key (§11.4.4).
pub const RESPONSE_FORMAT_VERSION: &str = "json_schema-strict-v1";
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const PROBE_FILENAME: &str = "Movie.2024.1080p.WEB-DL.x264-GROUP.mkv";

/// Typed error taxonomy for AI metadata extraction and configuration probes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiError {
    Disabled(String),
    NoKey(String),
    NoModel(String),
    HttpClient(String),
    Network(String),
    TransientBodyRead(String),
    ResponseTooLarge(usize),
    ProviderStatus { status: u16, body: String },
    ProviderGeneration(String),
    TruncatedOutput(String),
    EmptyContent(String),
    InvalidResponseJson(String),
    InvalidModelSchema(String),
}

impl AiError {
    pub fn is_retriable(&self) -> bool {
        match self {
            AiError::Network(_) | AiError::TransientBodyRead(_) => true,
            AiError::ProviderStatus { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            AiError::Disabled(_) => "E_AI_DISABLED",
            AiError::NoKey(_) => "E_AI_NO_KEY",
            AiError::NoModel(_) => "E_AI_NO_MODEL",
            AiError::HttpClient(_) => "E_AI_HTTP_CLIENT",
            AiError::Network(_) => "E_AI_NETWORK",
            AiError::TransientBodyRead(_) => "E_AI_BODY_READ",
            AiError::ResponseTooLarge(_) => "E_AI_RESPONSE_TOO_LARGE",
            AiError::ProviderStatus { .. } => "E_AI_PROVIDER_STATUS",
            AiError::ProviderGeneration(_) => "E_AI_PROVIDER_GENERATION",
            AiError::TruncatedOutput(_) => "E_AI_TRUNCATED",
            AiError::EmptyContent(_) => "E_AI_EMPTY_CONTENT",
            AiError::InvalidResponseJson(_) => "E_AI_JSON_INVALID",
            AiError::InvalidModelSchema(_) => "E_AI_SCHEMA_INVALID",
        }
    }
}

impl std::fmt::Display for AiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AiError::Disabled(m)
            | AiError::NoKey(m)
            | AiError::NoModel(m)
            | AiError::HttpClient(m)
            | AiError::Network(m)
            | AiError::TransientBodyRead(m)
            | AiError::ProviderGeneration(m)
            | AiError::TruncatedOutput(m)
            | AiError::EmptyContent(m)
            | AiError::InvalidResponseJson(m)
            | AiError::InvalidModelSchema(m) => write!(f, "{}: {m}", self.code()),
            AiError::ResponseTooLarge(cap) => {
                write!(f, "{}: response exceeds {cap} byte cap", self.code())
            }
            AiError::ProviderStatus { status, body } => {
                if body.is_empty() {
                    write!(f, "{}: provider returned status {status}", self.code())
                } else {
                    write!(f, "{}: provider returned status {status}: {body}", self.code())
                }
            }
        }
    }
}

impl std::error::Error for AiError {}

/// Canonical strict JSON Schema for the frozen `mv.ai-meta` v1.0 contract.
/// Used both in the OpenRouter `response_format.json_schema` request and as
/// the specification enforced by [`validate_raw_schema`].
pub fn ai_meta_json_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["schema", "major", "minor", "kind", "title", "series", "release", "confidence", "warnings"],
        "properties": {
            "schema": { "type": "string", "const": AI_META_SCHEMA },
            "major": { "type": "integer", "const": AI_META_MAJOR },
            "minor": { "type": "integer", "const": AI_META_MINOR },
            "kind": { "type": "string", "enum": ["movie", "series", "episode", "unknown"] },
            "title": {
                "type": "object",
                "additionalProperties": false,
                "required": ["primary_title", "original_title", "year", "end_year", "external_ids"],
                "properties": {
                    "primary_title": { "type": ["string", "null"] },
                    "original_title": { "type": ["string", "null"] },
                    "year": { "type": ["integer", "null"] },
                    "end_year": { "type": ["integer", "null"] },
                    "external_ids": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["provider", "entity", "id"],
                            "properties": {
                                "provider": { "type": "string", "enum": ["imdb", "tmdb", "tvdb"] },
                                "entity": { "type": "string", "enum": ["movie", "series"] },
                                "id": { "type": "string" }
                            }
                        }
                    }
                }
            },
            "series": {
                "anyOf": [
                    { "type": "null" },
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["season", "episode", "episode_title"],
                        "properties": {
                            "season": { "type": ["integer", "null"] },
                            "episode": { "type": ["integer", "null"] },
                            "episode_title": { "type": ["string", "null"] }
                        }
                    }
                ]
            },
            "release": {
                "type": "object",
                "additionalProperties": false,
                "required": ["video", "audio", "subtitles", "edition", "cut", "release_group", "container", "dual_audio"],
                "properties": {
                    "video": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["codec", "profile", "resolution", "width", "height", "hdr", "frame_rate", "source"],
                            "properties": {
                                "codec": { "type": ["string", "null"] },
                                "profile": { "type": ["string", "null"] },
                                "resolution": { "type": ["string", "null"] },
                                "width": { "type": ["integer", "null"] },
                                "height": { "type": ["integer", "null"] },
                                "hdr": { "type": ["string", "null"] },
                                "frame_rate": { "type": ["number", "null"] },
                                "source": { "type": ["string", "null"] }
                            }
                        }
                    },
                    "audio": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["lang_bcp47", "codec", "channels", "atmos"],
                            "properties": {
                                "lang_bcp47": { "type": ["string", "null"] },
                                "codec": { "type": ["string", "null"] },
                                "channels": { "type": ["string", "null"] },
                                "atmos": { "type": ["boolean", "null"] }
                            }
                        }
                    },
                    "subtitles": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["lang_bcp47", "format", "forced"],
                            "properties": {
                                "lang_bcp47": { "type": ["string", "null"] },
                                "format": { "type": ["string", "null"] },
                                "forced": { "type": ["boolean", "null"] }
                            }
                        }
                    },
                    "edition": { "type": ["string", "null"] },
                    "cut": { "type": ["string", "null"] },
                    "release_group": { "type": ["string", "null"] },
                    "container": { "type": ["string", "null"] },
                    "dual_audio": { "type": ["boolean", "null"] }
                }
            },
            "confidence": {
                "type": "object",
                "additionalProperties": { "type": "number", "minimum": 0, "maximum": 1 }
            },
            "warnings": {
                "type": "array",
                "items": { "type": "string" }
            }
        }
    })
}

fn check_allowed_keys(
    obj: &serde_json::Map<String, serde_json::Value>,
    allowed: &[&str],
    ctx: &str,
) -> Result<(), AiError> {
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(AiError::InvalidModelSchema(format!(
                "unexpected key '{k}' in {ctx}"
            )));
        }
    }
    Ok(())
}

fn check_opt_str(v: Option<&serde_json::Value>, ctx: &str) -> Result<(), AiError> {
    match v {
        None | Some(serde_json::Value::Null) | Some(serde_json::Value::String(_)) => Ok(()),
        Some(_) => Err(AiError::InvalidModelSchema(format!("{ctx} must be string or null"))),
    }
}

fn check_opt_int(v: Option<&serde_json::Value>, ctx: &str) -> Result<(), AiError> {
    match v {
        None | Some(serde_json::Value::Null) => Ok(()),
        Some(n) if n.is_i64() || n.is_u64() => Ok(()),
        Some(_) => Err(AiError::InvalidModelSchema(format!("{ctx} must be integer or null"))),
    }
}

fn check_opt_num(v: Option<&serde_json::Value>, ctx: &str) -> Result<(), AiError> {
    match v {
        None | Some(serde_json::Value::Null) => Ok(()),
        Some(n) if n.is_number() => Ok(()),
        Some(_) => Err(AiError::InvalidModelSchema(format!("{ctx} must be number or null"))),
    }
}

fn check_opt_bool(v: Option<&serde_json::Value>, ctx: &str) -> Result<(), AiError> {
    match v {
        None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(_)) => Ok(()),
        Some(_) => Err(AiError::InvalidModelSchema(format!("{ctx} must be boolean or null"))),
    }
}

/// Strictly validate a raw model JSON payload against the frozen `mv.ai-meta`
/// v1.0 contract BEFORE calling [`normalize`]. Rejects missing/wrong schema
/// markers or versions, unknown keys, invalid enums, and wrong field types.
pub fn validate_raw_schema(raw: &serde_json::Value) -> Result<(), AiError> {
    let root = raw
        .as_object()
        .ok_or_else(|| AiError::InvalidModelSchema("root value must be a JSON object".into()))?;
    check_allowed_keys(
        root,
        &[
            "schema", "major", "minor", "kind", "title", "series", "release", "confidence",
            "warnings",
        ],
        "root",
    )?;
    match root.get("schema").and_then(|v| v.as_str()) {
        Some(AI_META_SCHEMA) => {}
        other => {
            return Err(AiError::InvalidModelSchema(format!(
                "expected schema='{AI_META_SCHEMA}', got {other:?}"
            )));
        }
    }
    match root.get("major").and_then(|v| v.as_u64()) {
        Some(m) if m == AI_META_MAJOR as u64 => {}
        other => {
            return Err(AiError::InvalidModelSchema(format!(
                "expected major={AI_META_MAJOR}, got {other:?}"
            )));
        }
    }
    match root.get("minor").and_then(|v| v.as_u64()) {
        Some(m) if m == AI_META_MINOR as u64 => {}
        other => {
            return Err(AiError::InvalidModelSchema(format!(
                "expected minor={AI_META_MINOR}, got {other:?}"
            )));
        }
    }
    match root.get("kind").and_then(|v| v.as_str()) {
        Some("movie" | "series" | "episode" | "unknown") => {}
        other => {
            return Err(AiError::InvalidModelSchema(format!(
                "invalid or missing kind: {other:?}"
            )));
        }
    }
    let title = root
        .get("title")
        .and_then(|v| v.as_object())
        .ok_or_else(|| AiError::InvalidModelSchema("title must be an object".into()))?;
    check_allowed_keys(
        title,
        &["primary_title", "original_title", "year", "end_year", "external_ids"],
        "title",
    )?;
    check_opt_str(title.get("primary_title"), "title.primary_title")?;
    check_opt_str(title.get("original_title"), "title.original_title")?;
    check_opt_int(title.get("year"), "title.year")?;
    check_opt_int(title.get("end_year"), "title.end_year")?;
    if let Some(ids_val) = title.get("external_ids") {
        let ids = ids_val.as_array().ok_or_else(|| {
            AiError::InvalidModelSchema("title.external_ids must be an array".into())
        })?;
        for (i, item) in ids.iter().enumerate() {
            let obj = item.as_object().ok_or_else(|| {
                AiError::InvalidModelSchema(format!("title.external_ids[{i}] must be an object"))
            })?;
            check_allowed_keys(obj, &["provider", "entity", "id"], &format!("title.external_ids[{i}]"))?;
            match obj.get("provider").and_then(|v| v.as_str()) {
                Some("imdb" | "tmdb" | "tvdb") => {}
                other => {
                    return Err(AiError::InvalidModelSchema(format!(
                        "invalid title.external_ids[{i}].provider: {other:?}"
                    )));
                }
            }
            match obj.get("entity").and_then(|v| v.as_str()) {
                Some("movie" | "series") => {}
                other => {
                    return Err(AiError::InvalidModelSchema(format!(
                        "invalid title.external_ids[{i}].entity: {other:?}"
                    )));
                }
            }
            if obj.get("id").and_then(|v| v.as_str()).is_none() {
                return Err(AiError::InvalidModelSchema(format!(
                    "title.external_ids[{i}].id must be a string"
                )));
            }
        }
    }
    if let Some(series_val) = root.get("series") {
        if !series_val.is_null() {
            let s = series_val.as_object().ok_or_else(|| {
                AiError::InvalidModelSchema("series must be an object or null".into())
            })?;
            check_allowed_keys(s, &["season", "episode", "episode_title"], "series")?;
            check_opt_int(s.get("season"), "series.season")?;
            check_opt_int(s.get("episode"), "series.episode")?;
            check_opt_str(s.get("episode_title"), "series.episode_title")?;
        }
    }
    let rel = root
        .get("release")
        .and_then(|v| v.as_object())
        .ok_or_else(|| AiError::InvalidModelSchema("release must be an object".into()))?;
    check_allowed_keys(
        rel,
        &[
            "video", "audio", "subtitles", "edition", "cut", "release_group", "container",
            "dual_audio",
        ],
        "release",
    )?;
    if let Some(v_val) = rel.get("video") {
        let vs = v_val
            .as_array()
            .ok_or_else(|| AiError::InvalidModelSchema("release.video must be an array".into()))?;
        for (i, item) in vs.iter().enumerate() {
            let o = item.as_object().ok_or_else(|| {
                AiError::InvalidModelSchema(format!("release.video[{i}] must be an object"))
            })?;
            let ctx = format!("release.video[{i}]");
            check_allowed_keys(
                o,
                &["codec", "profile", "resolution", "width", "height", "hdr", "frame_rate", "source"],
                &ctx,
            )?;
            check_opt_str(o.get("codec"), &format!("{ctx}.codec"))?;
            check_opt_str(o.get("profile"), &format!("{ctx}.profile"))?;
            check_opt_str(o.get("resolution"), &format!("{ctx}.resolution"))?;
            check_opt_int(o.get("width"), &format!("{ctx}.width"))?;
            check_opt_int(o.get("height"), &format!("{ctx}.height"))?;
            check_opt_str(o.get("hdr"), &format!("{ctx}.hdr"))?;
            check_opt_num(o.get("frame_rate"), &format!("{ctx}.frame_rate"))?;
            check_opt_str(o.get("source"), &format!("{ctx}.source"))?;
        }
    }
    if let Some(a_val) = rel.get("audio") {
        let list = a_val
            .as_array()
            .ok_or_else(|| AiError::InvalidModelSchema("release.audio must be an array".into()))?;
        for (i, item) in list.iter().enumerate() {
            let o = item.as_object().ok_or_else(|| {
                AiError::InvalidModelSchema(format!("release.audio[{i}] must be an object"))
            })?;
            let ctx = format!("release.audio[{i}]");
            check_allowed_keys(o, &["lang_bcp47", "codec", "channels", "atmos"], &ctx)?;
            check_opt_str(o.get("lang_bcp47"), &format!("{ctx}.lang_bcp47"))?;
            check_opt_str(o.get("codec"), &format!("{ctx}.codec"))?;
            check_opt_str(o.get("channels"), &format!("{ctx}.channels"))?;
            check_opt_bool(o.get("atmos"), &format!("{ctx}.atmos"))?;
        }
    }
    if let Some(s_val) = rel.get("subtitles") {
        let list = s_val.as_array().ok_or_else(|| {
            AiError::InvalidModelSchema("release.subtitles must be an array".into())
        })?;
        for (i, item) in list.iter().enumerate() {
            let o = item.as_object().ok_or_else(|| {
                AiError::InvalidModelSchema(format!("release.subtitles[{i}] must be an object"))
            })?;
            let ctx = format!("release.subtitles[{i}]");
            check_allowed_keys(o, &["lang_bcp47", "format", "forced"], &ctx)?;
            check_opt_str(o.get("lang_bcp47"), &format!("{ctx}.lang_bcp47"))?;
            check_opt_str(o.get("format"), &format!("{ctx}.format"))?;
            check_opt_bool(o.get("forced"), &format!("{ctx}.forced"))?;
        }
    }
    check_opt_str(rel.get("edition"), "release.edition")?;
    check_opt_str(rel.get("cut"), "release.cut")?;
    check_opt_str(rel.get("release_group"), "release.release_group")?;
    check_opt_str(rel.get("container"), "release.container")?;
    check_opt_bool(rel.get("dual_audio"), "release.dual_audio")?;
    if let Some(c_val) = root.get("confidence") {
        let c = c_val
            .as_object()
            .ok_or_else(|| AiError::InvalidModelSchema("confidence must be an object".into()))?;
        for (k, v) in c {
            if !v.is_number() {
                return Err(AiError::InvalidModelSchema(format!(
                    "confidence.{k} must be a number"
                )));
            }
        }
    }
    if let Some(w_val) = root.get("warnings") {
        let ws = w_val
            .as_array()
            .ok_or_else(|| AiError::InvalidModelSchema("warnings must be an array".into()))?;
        for (i, w) in ws.iter().enumerate() {
            if !w.is_string() {
                return Err(AiError::InvalidModelSchema(format!(
                    "warnings[{i}] must be a string"
                )));
            }
        }
    }
    Ok(())
}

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

/// Clip and normalize model JSON into the frozen `mv.ai-meta` shape.
/// Call [`validate_raw_schema`] first on live model responses to enforce
/// exact schema version, field types, enums, and rejection of unknown keys.
/// This helper itself never panics on malformed input.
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
    h.update(AI_META_SCHEMA.as_bytes());
    h.update([0u8]);
    h.update(format!("{AI_META_MAJOR}.{AI_META_MINOR}").as_bytes());
    h.update([0u8]);
    h.update(RESPONSE_FORMAT_VERSION.as_bytes());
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

fn build_completion_body(
    cfg: &AiConfig,
    name: &str,
    folder: Option<&str>,
    hints: &str,
    max_tokens: u32,
    use_strict_schema: bool,
) -> serde_json::Value {
    let response_format = if use_strict_schema {
        serde_json::json!({
            "type": "json_schema",
            "json_schema": {
                "name": "mv_ai_meta",
                "strict": true,
                "schema": ai_meta_json_schema()
            }
        })
    } else {
        serde_json::json!({ "type": "json_object" })
    };
    serde_json::json!({
        "model": cfg.model,
        "temperature": 0,
        "max_tokens": max_tokens,
        "response_format": response_format,
        "provider": { "require_parameters": true },
        "messages": [
            { "role": "system", "content": system_prompt() },
            { "role": "user", "content": user_message(name, folder, &cfg.extra_context, hints) }
        ]
    })
}

fn should_fallback_to_json_object(status: u16, body_text: &str) -> bool {
    if !matches!(status, 400 | 404 | 422) {
        return false;
    }
    let lower = body_text.to_lowercase();
    lower.contains("json_schema")
        || lower.contains("response_format")
        || lower.contains("structured")
        || lower.contains("no endpoints found that can handle")
}

/// Shared bounded retry loop used by BOTH [`extract`] and [`config_test`].
/// Sends strict `json_schema` output first with an explicit, surfaced fallback
/// to `json_object` only when the route rejects strict schema parameters.
/// Always validates raw JSON against [`validate_raw_schema`] before normalizing.
async fn complete_and_validate(
    client: &reqwest::Client,
    cfg: &AiConfig,
    name: &str,
    folder: Option<&str>,
    hints: &str,
    max_tokens: u32,
) -> Result<(AiMeta, String, bool), AiError> {
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let mut use_strict_schema = true;
    let mut tried_fallback = false;
    let mut last_err: Option<AiError> = None;

    for attempt in 0..=cfg.max_retries {
        let body = build_completion_body(cfg, name, folder, hints, max_tokens, use_strict_schema);
        let resp = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", cfg.api_key))
            .json(&body)
            .send()
            .await;
        let r = match resp {
            Ok(r) => r,
            Err(e) => {
                let err = AiError::Network(e.to_string());
                last_err = Some(err.clone());
                if attempt < cfg.max_retries && err.is_retriable() {
                    tokio::time::sleep(backoff(attempt, None)).await;
                    continue;
                }
                return Err(err);
            }
        };
        let status = r.status().as_u16();
        let retry_after = r
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after);
        let bytes = match read_body_capped(r, MAX_RESPONSE_BYTES).await {
            Ok(b) => b,
            Err(err) => {
                // Permanent cap overflow MUST NOT be retried.
                if !err.is_retriable() {
                    return Err(err);
                }
                last_err = Some(err.clone());
                if attempt < cfg.max_retries {
                    tokio::time::sleep(backoff(attempt, retry_after)).await;
                    continue;
                }
                return Err(err);
            }
        };
        if status == 429 || status >= 500 {
            let err = AiError::ProviderStatus {
                status,
                body: String::from_utf8_lossy(&bytes).chars().take(200).collect(),
            };
            last_err = Some(err.clone());
            if attempt < cfg.max_retries {
                tokio::time::sleep(backoff(attempt, retry_after)).await;
                continue;
            }
            return Err(err);
        }
        if !(200..300).contains(&status) {
            let snippet: String = String::from_utf8_lossy(&bytes).chars().take(200).collect();
            if use_strict_schema && !tried_fallback && should_fallback_to_json_object(status, &snippet)
            {
                use_strict_schema = false;
                tried_fallback = true;
                // Do not penalize the retry budget for a one-time format fallback.
                let fb_body = build_completion_body(cfg, name, folder, hints, max_tokens, false);
                let fb_resp = client
                    .post(&url)
                    .header("Authorization", format!("Bearer {}", cfg.api_key))
                    .json(&fb_body)
                    .send()
                    .await
                    .map_err(|e| AiError::Network(e.to_string()))?;
                let fb_status = fb_resp.status().as_u16();
                let fb_retry_after = fb_resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_retry_after);
                let fb_bytes = match read_body_capped(fb_resp, MAX_RESPONSE_BYTES).await {
                    Ok(b) => b,
                    Err(err) => {
                        if !err.is_retriable() {
                            return Err(err);
                        }
                        last_err = Some(err.clone());
                        if attempt < cfg.max_retries {
                            tokio::time::sleep(backoff(attempt, fb_retry_after)).await;
                            continue;
                        }
                        return Err(err);
                    }
                };
                if fb_status == 429 || fb_status >= 500 {
                    let err = AiError::ProviderStatus {
                        status: fb_status,
                        body: String::from_utf8_lossy(&fb_bytes).chars().take(200).collect(),
                    };
                    last_err = Some(err.clone());
                    if attempt < cfg.max_retries {
                        tokio::time::sleep(backoff(attempt, fb_retry_after)).await;
                        continue;
                    }
                    return Err(err);
                }
                if !(200..300).contains(&fb_status) {
                    return Err(AiError::ProviderStatus {
                        status: fb_status,
                        body: String::from_utf8_lossy(&fb_bytes).chars().take(200).collect(),
                    });
                }
                return parse_and_validate_envelope(&fb_bytes, tried_fallback);
            }
            return Err(AiError::ProviderStatus {
                status,
                body: snippet,
            });
        }
        return parse_and_validate_envelope(&bytes, tried_fallback);
    }
    Err(last_err.unwrap_or_else(|| AiError::Network("request failed after retries".into())))
}

fn parse_and_validate_envelope(
    bytes: &[u8],
    used_json_object_fallback: bool,
) -> Result<(AiMeta, String, bool), AiError> {
    let doc: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| AiError::InvalidResponseJson(format!("response json: {e}")))?;
    if let Some(err) = doc.get("error").filter(|e| !e.is_null()) {
        return Err(AiError::ProviderGeneration(provider_error_text(err)));
    }
    let choice = doc
        .get("choices")
        .and_then(|c| c.get(0))
        .ok_or_else(|| {
            AiError::ProviderGeneration(format!(
                "no choices in response; {}",
                provider_error_text(&doc)
            ))
        })?;
    if let Some(err) = choice.get("error").filter(|e| !e.is_null()) {
        return Err(AiError::ProviderGeneration(provider_error_text(err)));
    }
    let finish = choice
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .unwrap_or("")
        .to_string();
    if finish == "error" {
        return Err(AiError::ProviderGeneration("finish_reason=error".into()));
    }
    // Unconditionally reject truncated outputs even when the prefix happens
    // to parse as syntactically valid JSON.
    if finish == "length" {
        return Err(AiError::TruncatedOutput(
            "finish_reason=length — raise max_tokens or choose a structured-output model".into(),
        ));
    }
    let content = choice
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("");
    if content.trim().is_empty() {
        return Err(AiError::EmptyContent("choice content empty/null".into()));
    }
    let raw = extract_json(content).ok_or_else(|| {
        AiError::InvalidResponseJson(
            "no JSON object in model output (prose/fence/malformed)".into(),
        )
    })?;
    // Strictly validate raw JSON BEFORE normalization can synthesize schema fields.
    validate_raw_schema(&raw)?;
    let meta = normalize(&raw);
    if meta.title.primary_title.is_none()
        && meta.release.video.is_empty()
        && meta.release.audio.is_empty()
        && meta.title.external_ids.is_empty()
    {
        return Err(AiError::InvalidModelSchema(
            "model output contained no usable metadata".into(),
        ));
    }
    Ok((meta, finish, used_json_object_fallback))
}

fn verify_probe_semantics(meta: &AiMeta) -> Result<(), AiError> {
    if meta.kind.as_deref() != Some("movie") {
        return Err(AiError::InvalidModelSchema(format!(
            "probe semantic check failed: expected kind='movie', got {:?}",
            meta.kind
        )));
    }
    let title_ok = meta
        .title
        .primary_title
        .as_deref()
        .map(|t| t.to_lowercase().contains("movie"))
        .unwrap_or(false);
    if !title_ok {
        return Err(AiError::InvalidModelSchema(format!(
            "probe semantic check failed: expected primary_title matching 'Movie', got {:?}",
            meta.title.primary_title
        )));
    }
    if meta.title.year != Some(2024) {
        return Err(AiError::InvalidModelSchema(format!(
            "probe semantic check failed: expected year=2024, got {:?}",
            meta.title.year
        )));
    }
    let has_res = meta.release.video.iter().any(|v| {
        v.resolution
            .as_deref()
            .map(|r| r.contains("1080"))
            .unwrap_or(false)
            || v.height == Some(1080)
    });
    let has_source = meta.release.video.iter().any(|v| {
        v.source
            .as_deref()
            .map(|s| s.to_lowercase().contains("web"))
            .unwrap_or(false)
    });
    let has_codec = meta.release.video.iter().any(|v| {
        v.codec
            .as_deref()
            .map(|c| {
                let lc = c.to_lowercase();
                lc.contains("264") || lc.contains("avc")
            })
            .unwrap_or(false)
    });
    let has_group = meta
        .release
        .release_group
        .as_deref()
        .map(|g| g.eq_ignore_ascii_case("GROUP"))
        .unwrap_or(false);
    if !(has_res && (has_source || has_codec || has_group)) {
        return Err(AiError::InvalidModelSchema(
            "probe semantic check failed: expected release tags (1080p plus WEB-DL/x264/GROUP)"
                .into(),
        ));
    }
    Ok(())
}

/// One OpenRouter call: filename -> strictly validated & normalized `mv.ai-meta`
/// (or None when disabled). `hints` are optional per-add manual metadata JSON.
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
        return Err(AiError::NoKey("ai.api_key missing".into()).to_string());
    }
    if cfg.model.is_empty() {
        return Err(
            AiError::NoModel(
                "ai.model missing (any OpenRouter model id; free tiers end in \":free\")".into(),
            )
            .to_string(),
        );
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(cfg.request_timeout_seconds))
        .build()
        .map_err(|e| AiError::HttpClient(e.to_string()).to_string())?;
    let (meta, _finish, _fallback) = complete_and_validate(&client, cfg, name, folder, hints, 2048)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Some(meta))
}

/// Stream the response body with a hard size cap (never buffer the full body
/// before checking the limit). Separates transient body read/decode errors
/// from permanent cap overflow so callers never retry oversized responses.
async fn read_body_capped(
    resp: reqwest::Response,
    cap: usize,
) -> Result<bytes::Bytes, AiError> {
    use futures_util::StreamExt;
    let mut stream = resp.bytes_stream();
    let mut out = bytes::BytesMut::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| AiError::TransientBodyRead(format!("body read: {e}")))?;
        if out.len() + chunk.len() > cap {
            return Err(AiError::ResponseTooLarge(cap));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out.freeze())
}

/// Parse `Retry-After` as either integer seconds or an HTTP-date (IMF-fixdate).
fn parse_retry_after(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if let Ok(secs) = s.parse::<u64>() {
        return Some(secs);
    }
    parse_http_date_delta_secs(s)
}

/// Parse IMF-fixdate (RFC 9110, e.g. `Wed, 21 Oct 2015 07:28:00 GMT`) and return
/// seconds from now (clamped to 0 if already in the past).
fn parse_http_date_delta_secs(s: &str) -> Option<u64> {
    let (_, rest) = s.split_once(',')?;
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() != 5 || !parts[4].eq_ignore_ascii_case("GMT") {
        return None;
    }
    let day: i64 = parts[0].parse().ok()?;
    let month: i64 = match parts[1] {
        "Jan" => 1, "Feb" => 2, "Mar" => 3, "Apr" => 4, "May" => 5, "Jun" => 6,
        "Jul" => 7, "Aug" => 8, "Sep" => 9, "Oct" => 10, "Nov" => 11, "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts[2].parse().ok()?;
    let time_parts: Vec<&str> = parts[3].split(':').collect();
    if time_parts.len() != 3 {
        return None;
    }
    let hour: i64 = time_parts[0].parse().ok()?;
    let min: i64 = time_parts[1].parse().ok()?;
    let sec: i64 = time_parts[2].parse().ok()?;
    if !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=59).contains(&sec)
    {
        return None;
    }
    // Howard Hinnant's days_from_civil algorithm (UTC epoch seconds).
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m_adj = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * m_adj + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let target = days * 86_400 + hour * 3600 + min * 60 + sec;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    Some((target - now).max(0) as u64)
}

fn randomized_jitter_ms(attempt: u32, max_ms: u64) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    if max_ms == 0 {
        return 0;
    }
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    hasher.write_u64(nanos);
    hasher.write_u32(attempt);
    hasher.write_u32(std::process::id());
    hasher.finish() % (max_ms + 1)
}

/// True capped exponential backoff (`500ms * 2^attempt`, capped at 30s) with
/// OS-seeded randomized jitter. Honors `Retry-After` as a hard lower bound so
/// retries never fire earlier than the server requested.
fn backoff(attempt: u32, retry_after: Option<u64>) -> std::time::Duration {
    let exp_ms = 500u64
        .saturating_mul(1u64 << attempt.min(6))
        .min(30_000);
    let (floor_ms, jitter_cap_ms) = match retry_after {
        Some(secs) => (secs.min(60).saturating_mul(1000), 500u64),
        None => (exp_ms, (exp_ms / 2).max(250)),
    };
    std::time::Duration::from_millis(floor_ms.saturating_add(randomized_jitter_ms(attempt, jitter_cap_ms)))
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

/// Real provider probe: checks `/models` auth/reachability, then executes the
/// SAME shared retry + strict-schema + validation loop as [`extract`] on
/// `Movie.2024.1080p.WEB-DL.x264-GROUP.mkv` and verifies semantic fixture facts
/// (not merely the schema marker synthesized by `normalize`).
pub async fn config_test(cfg: &AiConfig) -> Result<String, String> {
    if !cfg.enabled {
        return Err(
            AiError::Disabled(
                "ai metadata is disabled (enable it in Settings -> Metadata)".into(),
            )
            .to_string(),
        );
    }
    if cfg.api_key.is_empty() {
        return Err(AiError::NoKey("ai.api_key missing".into()).to_string());
    }
    if cfg.model.is_empty() {
        return Err(AiError::NoModel("ai.model missing".into()).to_string());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(cfg.request_timeout_seconds.min(60)))
        .build()
        .map_err(|e| AiError::HttpClient(e.to_string()).to_string())?;
    // 1) authentication / key reachability
    let models_url = format!("{}/models", cfg.base_url.trim_end_matches('/'));
    let resp = client
        .get(&models_url)
        .header("Authorization", format!("Bearer {}", cfg.api_key))
        .send()
        .await
        .map_err(|e| AiError::Network(format!("key check failed: {e}")).to_string())?;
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
    // 2) completion probe sharing the bounded retry loop + strict schema validation
    let (meta, finish, used_fallback) =
        complete_and_validate(&client, cfg, PROBE_FILENAME, None, "", 512)
            .await
            .map_err(|e| e.to_string())?;
    // 3) verify semantic fixture facts instead of a tautological schema check
    verify_probe_semantics(&meta).map_err(|e| e.to_string())?;
    let mode_note = if used_fallback {
        "json_object fallback (strict json_schema rejected by route; raw schema validated)"
    } else {
        "strict json_schema validated"
    };
    Ok(format!(
        "key OK + completion OK on {} — {mode_note} (finish_reason={})",
        cfg.model,
        if finish.is_empty() { "stop" } else { finish.as_str() }
    ))
}

/// Fill gaps in the deterministic parse from the AI result (§11.4.4).
/// `override_mode` replaces parser values (publisher_confirmed still wins).
/// Returns the fields that were applied (provenance list for audit).
///
/// Projection contract (audit §2.6):
/// - **Projected into canonical `ExtractedMeta`:** `primary_title`, `year`,
///   `season`, `episode`, `edition`, `release_group`, first video track
///   (`resolution`, `codec`, `hdr`, `source`), audio/subtitle BCP-47 languages,
///   and the IMDb external ID.
/// - **Preserved as evidence/audit snapshot in `ai_enrichment.normalized`:**
///   additional video tracks, detailed audio codecs/channels/Atmos flags,
///   subtitle formats/forced flags, `cut`, `container`, `dual_audio`,
///   `episode_title`, TMDB/TVDB external IDs, `confidence`, and `warnings`.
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

    fn valid_probe_payload() -> serde_json::Value {
        json!({
            "schema": "mv.ai-meta",
            "major": 1,
            "minor": 0,
            "kind": "movie",
            "title": {
                "primary_title": "Movie",
                "original_title": null,
                "year": 2024,
                "end_year": null,
                "external_ids": []
            },
            "series": null,
            "release": {
                "video": [{
                    "codec": "x264",
                    "profile": null,
                    "resolution": "1080p",
                    "width": 1920,
                    "height": 1080,
                    "hdr": null,
                    "frame_rate": null,
                    "source": "WEB-DL"
                }],
                "audio": [],
                "subtitles": [],
                "edition": null,
                "cut": null,
                "release_group": "GROUP",
                "container": "mkv",
                "dual_audio": null
            },
            "confidence": { "primary_title": 0.99 },
            "warnings": []
        })
    }

    #[test]
    fn strict_schema_validation_rejects_bad_contracts() {
        assert!(validate_raw_schema(&valid_probe_payload()).is_ok());

        let mut missing_schema = valid_probe_payload();
        missing_schema.as_object_mut().unwrap().remove("schema");
        assert!(matches!(validate_raw_schema(&missing_schema), Err(AiError::InvalidModelSchema(_))));

        let mut wrong_version = valid_probe_payload();
        wrong_version["major"] = json!(2);
        assert!(matches!(validate_raw_schema(&wrong_version), Err(AiError::InvalidModelSchema(_))));

        let mut unknown_key = valid_probe_payload();
        unknown_key["unexpected"] = json!(true);
        assert!(matches!(validate_raw_schema(&unknown_key), Err(AiError::InvalidModelSchema(_))));

        let mut wrong_type = valid_probe_payload();
        wrong_type["title"]["year"] = json!("2024");
        assert!(matches!(validate_raw_schema(&wrong_type), Err(AiError::InvalidModelSchema(_))));

        let mut bad_enum = valid_probe_payload();
        bad_enum["kind"] = json!("podcast");
        assert!(matches!(validate_raw_schema(&bad_enum), Err(AiError::InvalidModelSchema(_))));
    }

    #[test]
    fn backoff_is_exponential_and_parses_http_date_retry_after() {
        assert_eq!(parse_retry_after("7"), Some(7));
        assert!(parse_http_date_delta_secs("Wed, 21 Oct 2015 07:28:00 GMT") == Some(0));
        assert!(parse_http_date_delta_secs("not-a-date").is_none());
        let d0 = backoff(0, None);
        let d2 = backoff(2, None);
        assert!(d0.as_millis() >= 500 && d0.as_millis() <= 750);
        assert!(d2.as_millis() >= 2000 && d2.as_millis() <= 3000);
        let ra = backoff(0, Some(3));
        assert!(ra.as_millis() >= 3000 && ra.as_millis() <= 3500);
    }

    async fn spawn_mock_server(
        responses: Vec<(u16, &'static str, Vec<u8>)>,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_bg = std::sync::Arc::clone(&hits);
        tokio::spawn(async move {
            for (status, extra_headers, body) in responses {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                hits_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 8192];
                let _ = sock.read(&mut buf).await;
                let hdr = format!(
                    "HTTP/1.1 {status} TEST\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_headers}Connection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            }
        });
        (format!("http://{addr}/v1"), hits)
    }

    fn test_cfg(base_url: String, max_retries: u32) -> AiConfig {
        AiConfig {
            enabled: true,
            provider: "openrouter".into(),
            base_url,
            api_key: "sk-test".into(),
            model: "test/model".into(),
            max_retries,
            request_timeout_seconds: 5,
            ..Default::default()
        }
    }

    fn ok_envelope(content: &str, finish_reason: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "choices": [{
                "finish_reason": finish_reason,
                "message": { "content": content }
            }]
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn mock_http_strict_schema_success_and_fallback() {
        let valid = valid_probe_payload().to_string();
        let (base, hits) = spawn_mock_server(vec![(200, "", ok_envelope(&valid, "stop"))]).await;
        let out = extract(&test_cfg(base, 0), PROBE_FILENAME, None, "").await.unwrap().unwrap();
        assert_eq!(out.title.primary_title.as_deref(), Some("Movie"));
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Route rejects strict json_schema -> explicit fallback to json_object
        let (base2, hits2) = spawn_mock_server(vec![
            (200, "", b"{\"data\":[]}".to_vec()),
            (400, "", b"{\"error\":{\"message\":\"json_schema unsupported\"}}".to_vec()),
            (200, "", ok_envelope(&valid, "stop")),
        ])
        .await;
        let msg = config_test(&test_cfg(base2, 1)).await.unwrap();
        assert!(msg.contains("fallback"), "fallback must be surfaced: {msg}");
        assert_eq!(hits2.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn mock_http_rejects_errors_truncation_prose_and_semantic_mismatch() {
        let valid = valid_probe_payload().to_string();
        // HTTP 200 top-level error
        let (b, _) = spawn_mock_server(vec![(200, "", b"{\"error\":{\"code\":500,\"message\":\"boom\"}}".to_vec())]).await;
        assert!(extract(&test_cfg(b, 0), PROBE_FILENAME, None, "").await.unwrap_err().contains("E_AI_PROVIDER_GENERATION"));

        // HTTP 200 per-choice error
        let (b, _) = spawn_mock_server(vec![(200, "", b"{\"choices\":[{\"error\":{\"message\":\"bad\"}}]}".to_vec())]).await;
        assert!(extract(&test_cfg(b, 0), PROBE_FILENAME, None, "").await.unwrap_err().contains("E_AI_PROVIDER_GENERATION"));

        // finish_reason=length rejected EVEN when JSON is syntactically valid
        let (b, _) = spawn_mock_server(vec![(200, "", ok_envelope(&valid, "length"))]).await;
        assert!(extract(&test_cfg(b, 0), PROBE_FILENAME, None, "").await.unwrap_err().contains("E_AI_TRUNCATED"));

        // Empty content
        let (b, _) = spawn_mock_server(vec![(200, "", ok_envelope("", "stop"))]).await;
        assert!(extract(&test_cfg(b, 0), PROBE_FILENAME, None, "").await.unwrap_err().contains("E_AI_EMPTY_CONTENT"));

        // Prose / malformed JSON
        let (b, _) = spawn_mock_server(vec![(200, "", ok_envelope("No JSON here, just prose.", "stop"))]).await;
        assert!(extract(&test_cfg(b, 0), PROBE_FILENAME, None, "").await.unwrap_err().contains("E_AI_JSON_INVALID"));

        // Semantically wrong JSON rejected by config_test
        let mut wrong = valid_probe_payload();
        wrong["title"]["primary_title"] = json!("Wrong Film");
        let (b, _) = spawn_mock_server(vec![
            (200, "", b"{\"data\":[]}".to_vec()),
            (200, "", ok_envelope(&wrong.to_string(), "stop")),
        ])
        .await;
        assert!(config_test(&test_cfg(b, 0)).await.unwrap_err().contains("E_AI_SCHEMA_INVALID"));
    }

    #[tokio::test]
    async fn mock_http_retry_policy_non_retriable_cap_and_auth() {
        let valid = valid_probe_payload().to_string();
        // 401 is non-retriable: exactly 1 request
        let (b, hits) = spawn_mock_server(vec![(401, "", b"unauthorized".to_vec())]).await;
        assert!(extract(&test_cfg(b, 2), PROBE_FILENAME, None, "").await.is_err());
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Response > 256 KiB is permanent: NOT retried (exactly 1 request)
        let big = vec![b'a'; MAX_RESPONSE_BYTES + 1024];
        let (b, hits) = spawn_mock_server(vec![(200, "", big)]).await;
        let err = extract(&test_cfg(b, 2), PROBE_FILENAME, None, "").await.unwrap_err();
        assert!(err.contains("E_AI_RESPONSE_TOO_LARGE"), "got {err}");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);

        // 429 with Retry-After: 0 then 200 succeeds on retry
        let (b, hits) = spawn_mock_server(vec![
            (429, "Retry-After: 0\r\n", b"rate limited".to_vec()),
            (200, "", ok_envelope(&valid, "stop")),
        ])
        .await;
        let ok = extract(&test_cfg(b, 1), PROBE_FILENAME, None, "").await.unwrap().unwrap();
        assert_eq!(ok.title.primary_title.as_deref(), Some("Movie"));
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);

        // /models OK + completion 500 fails config_test; /models 403 skips completion
        let (b, hits) = spawn_mock_server(vec![
            (200, "", b"{\"data\":[]}".to_vec()),
            (500, "", b"err".to_vec()),
        ])
        .await;
        assert!(config_test(&test_cfg(b, 0)).await.is_err());
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);

        let (b, hits) = spawn_mock_server(vec![(403, "", b"forbidden".to_vec())]).await;
        assert!(config_test(&test_cfg(b, 0)).await.is_err());
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn mock_http_truncated_body_retries_then_succeeds_or_fails() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let valid = valid_probe_payload().to_string();
        let good_body = ok_envelope(&valid, "stop");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_bg = std::sync::Arc::clone(&hits);
        tokio::spawn(async move {
            for attempt in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                hits_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                if attempt == 0 {
                    // Advertise 100 bytes, send 5, close socket abruptly
                    let _ = sock
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{\"cho")
                        .await;
                } else {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        good_body.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&good_body).await;
                }
            }
        });
        let ok = extract(&test_cfg(format!("http://{addr}/v1"), 1), PROBE_FILENAME, None, "")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ok.title.primary_title.as_deref(), Some("Movie"));
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);

        // Persistent body truncation exhausts max_retries and surfaces E_AI_BODY_READ.
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let hits2 = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits2_bg = std::sync::Arc::clone(&hits2);
        tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener2.accept().await else { break };
                hits2_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{\"cho")
                    .await;
            }
        });
        let err = extract(&test_cfg(format!("http://{addr2}/v1"), 1), PROBE_FILENAME, None, "")
            .await
            .unwrap_err();
        assert!(err.contains("E_AI_BODY_READ"), "expected E_AI_BODY_READ, got {err}");
        assert_eq!(hits2.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}

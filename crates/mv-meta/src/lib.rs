//! mv-meta: filename/folder metadata parsing with provenance (SRD §13.3, §11.3).
//!
//! Order: filename parse → parent-folder parse → manual correction → confirm.
//! A failed extraction NEVER blocks anything: malformed names yield an empty
//! result, never a panic. Every extracted field carries provenance.

use serde::{Deserialize, Serialize};

/// Provenance values (SRD §11.3): filename | folder | ai_suggested |
/// external_database | publisher_confirmed | unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    #[default]
    Unknown,
    Filename,
    Folder,
    AiSuggested,
    ExternalDatabase,
    PublisherConfirmed,
}

/// One extracted field: value + where it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Field<T> {
    pub value: Option<T>,
    pub provenance: Provenance,
}

impl<T> Field<T> {
    pub fn some(value: T, provenance: Provenance) -> Field<T> {
        Field { value: Some(value), provenance }
    }
}

impl<T> Field<T> {
    fn is_none(&self) -> bool {
        self.value.is_none()
    }
}

impl<T> Default for Field<T> {
    fn default() -> Self {
        Field { value: None, provenance: Provenance::Unknown }
    }
}

/// Extracted metadata (all optional; unknown = None + provenance unknown).
/// M11.4 live-test fix: `#[serde(default)]` at the container makes
/// deserialization tolerate ANY missing field — `staged job.json` (written by
/// `add`) and `--metadata-json` files previously failed with "missing field"
/// whenever a field was absent (Serialize skipped Nones but Deserialize
/// demanded every field — the standalone `mediavault publish` CLI path could
/// never roundtrip a staged job).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtractedMeta {
    #[serde(skip_serializing_if = "Field::is_none")]
    pub kind: Field<String>, // movie | series | episode
    #[serde(skip_serializing_if = "Field::is_none")]
    pub primary_title: Field<String>,
    #[serde(skip_serializing_if = "Field::is_none")]
    pub year: Field<i64>,
    #[serde(skip_serializing_if = "Field::is_none")]
    pub season: Field<i64>,
    #[serde(skip_serializing_if = "Field::is_none")]
    pub episode: Field<i64>,
    #[serde(skip_serializing_if = "Field::is_none")]
    pub episode_title: Field<String>,
    #[serde(skip_serializing_if = "Field::is_none")]
    pub resolution: Field<String>, // 2160p | 1080p | 720p | 480p | ...
    #[serde(skip_serializing_if = "Field::is_none")]
    pub codec: Field<String>,      // x264 | x265 | HEVC | H.264 | AV1 ...
    #[serde(skip_serializing_if = "Field::is_none")]
    pub hdr: Field<String>,        // HDR10 | HDR10+ | DV | HLG
    #[serde(skip_serializing_if = "Field::is_none")]
    pub source: Field<String>,     // BluRay | WEB-DL | WEBRip | HDTV | BDRip
    #[serde(skip_serializing_if = "Field::is_none")]
    pub edition: Field<String>,    // Extended | Remastered | ...
    #[serde(skip_serializing_if = "Field::is_none")]
    pub release_group: Field<String>,
    #[serde(skip_serializing_if = "Field::is_none")]
    pub container: Field<String>,  // extension only (mkv | mp4 | ...)
    #[serde(skip_serializing_if = "Field::is_none")]
    pub imdb_id: Field<String>,    // tt1234567
    #[serde(skip_serializing_if = "Field::is_none")]
    pub audio_langs: Field<Vec<String>>,   // BCP 47 tags
    #[serde(skip_serializing_if = "Field::is_none")]
    pub subtitle_langs: Field<Vec<String>>,
    #[serde(skip_serializing_if = "Field::is_none")]
    pub duration_seconds: Field<f64>,
}

/// Full parse result of one media file path.
#[derive(Debug, Clone, Default)]
pub struct ParseResult {
    pub meta: ExtractedMeta,
    /// Lowercased searchable text: title + aliases + filename + langs + label parts.
    pub search_terms: Vec<String>,
}

/// Language tag normalization: ISO 639-1/2 → BCP 47 (v1: pass-through of
/// well-known tags; unknown tags are kept lowercase).
pub fn normalize_lang(tag: &str) -> Option<String> {
    let t = tag.trim().to_lowercase();
    if t.len() < 2 || t.len() > 8 || !t.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    const KNOWN: &[&str] = &[
        "en", "ja", "hi", "ta", "te", "kn", "ml", "bn", "mr", "pa", "fr", "es", "de", "it", "ru",
        "ko", "zh", "pt", "ar", "tr", "id", "th", "vi", "pl", "nl", "sv", "no", "da", "fi", "he",
        "fa", "ur", "uk", "cs", "el", "hu", "ro", "ms", "eng", "hin", "tam", "tel", "jpn", "fra",
        "deu", "spa", "ita", "rus", "kor", "zho", "por", "ara", "tha", "vie", "nld", "fin", "heb",
        "fas", "urd", "ukr", "ces", "ell", "hun", "ron", "msa", "kan", "mal", "ben", "mar", "pan",
        "telugu",
    ];
    if KNOWN.contains(&t.as_str()) { Some(t) } else { None }
}

fn lower_ascii_eq(s: &str, pat: &str) -> bool {
    s.eq_ignore_ascii_case(pat)
}

/// Parse a filename (+ optional parent folder path) into metadata.
pub fn parse_path(path: &str) -> ParseResult {
    let mut r = ParseResult::default();
    let m = &mut r.meta;
    // container from extension
    // robust stem/ext extraction: ".mkv" is an extension with empty stem
    let fname = std::path::Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let (file_stem, ext) = match fname.rfind('.') {
        Some(i) if i > 0 => (&fname[..i], Some(fname[i + 1..].to_ascii_lowercase())),
        Some(i) => ("", Some(fname[i + 1..].to_ascii_lowercase())),
        None => (fname, None),
    };
    if let Some(e) = ext {
        m.container = Field::some(e, Provenance::Filename);
    }
    let folder = std::path::Path::new(path)
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("");

    let tokens = tokenize(file_stem);
    parse_tokens(&tokens, m, Provenance::Filename);

    // folder-level hints: imdb id folder, season pack folder etc.
    if let Some(id) = extract_imdb_id(folder) {
        m.imdb_id = Field::some(id, Provenance::Folder);
    }
    if m.primary_title.value.is_none() {
        let ft = tokens_of(folder);
        if let Some(t) = title_from_tokens(&ft) {
            m.primary_title = Field::some(t, Provenance::Folder);
        }
    }
    // kind
    let has_ep = m.episode.value.is_some() || m.season.value.is_some();
    let kind = if has_ep { "episode" } else { "movie" };
    m.kind = Field::some(kind.to_string(), Provenance::Filename);

    // search terms
    let mut terms = Vec::new();
    if let Some(t) = &m.primary_title.value {
        terms.push(t.to_lowercase());
    }
    terms.push(file_stem.to_lowercase());
    terms.push(folder.to_lowercase());
    if let Some(l) = &m.audio_langs.value { terms.extend(l.iter().cloned()); }
    if let Some(l) = &m.subtitle_langs.value { terms.extend(l.iter().cloned()); }
    if let Some(g) = &m.release_group.value { terms.push(g.to_lowercase()); }
    r.search_terms = terms;
    r
}

fn tokens_of(s: &str) -> Vec<String> {
    s.replace('.', " ")
        .split_whitespace()
        .map(|t| t.to_string())
        .collect()
}

/// Tokenize: split on dots/underscores/spaces/brackets, keep SxxEyy as one token.
fn tokenize(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let norm = s.replace(['.', '_', '[', ']', '(', ')', '{', '}'], " ");
    for chunk in norm.split_whitespace() {
        if is_se_token(chunk) {
            out.push(chunk.to_string());
        } else {
            for t in chunk.split(['-', '+']) {
                if !t.is_empty() {
                    out.push(t.to_string());
                }
            }
        }
    }
    out
}

fn is_se_token(t: &str) -> bool {
    let u = t.to_ascii_uppercase();
    (u.starts_with('S') && u.contains('E') && u.len() >= 4 && u[1..].chars().all(|c| c.is_ascii_digit() || c == 'E'))
        || u.starts_with("SEASON")
        || (u.len() >= 3 && u.starts_with('E') && u[1..].chars().all(|c| c.is_ascii_digit()))
}

fn extract_imdb_id(s: &str) -> Option<String> {
    // tt + exactly 7 or 8 digits, on its own (case-insensitive scan)
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b't' && bytes[i + 1] == b't' {
            let digits_start = i + 2;
            let mut j = digits_start;
            while j < bytes.len() && bytes[j].is_ascii_digit() && j - digits_start < 9 {
                j += 1;
            }
            let n = j - digits_start;
            if (7..=8).contains(&n) {
                // ensure boundaries are non-alphanumeric
                let ok_before = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                let ok_after = j >= bytes.len() || !bytes[j].is_ascii_alphanumeric();
                if ok_before && ok_after {
                    return Some(s[i..j].to_string());
                }
            }
        }
        i += 1;
    }
    None
}

fn parse_num(t: &str) -> Option<i64> {
    t.parse::<i64>().ok()
}

fn parse_tokens(tokens: &[String], m: &mut ExtractedMeta, prov: Provenance) {
    let mut title_tokens: Vec<String> = Vec::new();
    let mut ep_title_tokens: Vec<String> = Vec::new();
    let mut in_episode_title = false;
    let mut idx = 0;
    while idx < tokens.len() {
        let t = &tokens[idx];
        let u = t.to_ascii_uppercase();

        // SxxExx (single token)
        if let Some((season, episode, _)) = parse_se_token(&u) {
            m.season = Field::some(season, prov);
            m.episode = Field::some(episode, prov);
            idx += 1;
            // episode title may follow after a dash already split; treat
            // remaining tokens as episode title until a quality marker
            let mut ep_title = Vec::new();
            while idx < tokens.len() && !is_tech_token(&tokens[idx]) {
                ep_title.push(tokens[idx].clone());
                idx += 1;
            }
            if !ep_title.is_empty() {
                m.episode_title = Field::some(ep_title.join(" "), prov);
            }
            continue;
        }
        if is_season_only_token(&u) {
            if let Some(n) = parse_num(&u[1..]) {
                m.season = Field::some(n, prov);
                in_episode_title = m.episode.value.is_some();
                idx += 1;
                continue;
            }
        }
        if u == "SEASON" && idx + 1 < tokens.len() {
            if let Some(n) = parse_num(&tokens[idx + 1]) {
                m.season = Field::some(n, prov);
                idx += 2;
                continue;
            }
        }
        if u.starts_with('E') && u.len() > 1 && u[1..].chars().all(|c| c.is_ascii_digit()) {
            if let Some(n) = parse_num(&u[1..]) {
                m.episode = Field::some(n, prov);
                in_episode_title = m.season.value.is_some();
                idx += 1;
                continue;
            }
        }
        // year 1900..2100
        if u.len() == 4 && u.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(y) = u.parse::<i64>() {
                if (1900..=2100).contains(&y) {
                    m.year = Field::some(y, prov);
                    idx += 1;
                    continue;
                }
            }
        }
        // resolution 2160p / 1080P / 4K
        if let Some(res) = parse_resolution(&u) {
            m.resolution = Field::some(res, prov);
            idx += 1;
            continue;
        }
        // codec
        if let Some(c) = parse_codec(&u) {
            m.codec = Field::some(c, prov);
            idx += 1;
            continue;
        }
        // hdr
        if let Some(h) = parse_hdr(&u) {
            m.hdr = Field::some(h, prov);
            idx += 1;
            continue;
        }
        // source
        if let Some(s) = parse_source(&u, tokens, idx) {
            m.source = Field::some(s, prov);
            idx += if u == "WEB" && idx + 1 < tokens.len() && lower_ascii_eq(&tokens[idx + 1], "DL") { 2 } else { 1 };
            continue;
        }
        // edition
        for e in ["EXTENDED", "REMASTERED", "UNRATED", "DIRECTORS.CUT", "IMAX"] {
            if u.contains(e) {
                m.edition = Field::some(e.replace('.', " ").to_string(), prov);
            }
        }
        // language tags: treat tokens of 2-5 letters that match known langs
        if let Some(lang) = normalize_lang(t) {
            if lang.len() == t.len() && is_standalone_lang_slot(tokens, idx) {
                m.audio_langs.value.get_or_insert_with(Vec::new).push(lang.clone());
                m.audio_langs.provenance = prov;
                idx += 1;
                continue;
            }
        }
        if !is_tech_token(t) {
            if in_episode_title {
                ep_title_tokens.push(t.clone());
            } else {
                title_tokens.push(t.clone());
            }
        }
        idx += 1;
    }
    if let Some(group) = release_group_from_tokens(tokens) {
        m.release_group = Field::some(group, prov);
    }
    // the release-group token is never part of the title
    if let Some(g) = &m.release_group.value {
        if title_tokens.last().map(|t| t == g).unwrap_or(false) {
            title_tokens.pop();
        }
    }
    if let Some(t) = title_from_tokens(&title_tokens) {
        m.primary_title = Field::some(t, prov);
    }
    if !ep_title_tokens.is_empty() {
        m.episode_title = Field::some(ep_title_tokens.join(" "), prov);
    }
    if let Some(id) = tokens.iter().find_map(|t| extract_imdb_id(t)) {
        m.imdb_id = Field::some(id, prov);
    }
}

fn is_standalone_lang_slot(tokens: &[String], idx: usize) -> bool {
    // language tags appear as {lang}-audio or plain lang tokens between tech tags
    let t = &tokens[idx];
    t.len() <= 5
}

fn release_group_from_tokens(tokens: &[String]) -> Option<String> {
    // heuristic: a trailing token after the last known tech token that is
    // alphabetic and 2..=16 chars
    for t in tokens.iter().rev() {
        if is_tech_token(t) {
            return None;
        }
        if t.len() >= 2 && t.len() <= 16 && t.chars().all(|c| c.is_ascii_alphanumeric()) {
            let _ = t;
            // only treat as group if preceded by tech tokens (typical scene layout)
            let pos = tokens.iter().position(|x| x == t)?;
            if tokens[pos.min(tokens.len() - 1)..].len() >= 1
                && tokens[..pos].iter().any(|x| is_tech_token(x))
            {
                return Some(t.clone());
            }
            return None;
        }
    }
    None
}

fn title_from_tokens(tokens: &[String]) -> Option<String> {
    // stop at first tech token or year
    let mut parts = Vec::new();
    for t in tokens {
        if is_tech_token(t) {
            break;
        }
        let u = t.to_ascii_uppercase();
        if u.len() == 4 && u.chars().all(|c| c.is_ascii_digit()) && u.parse::<i64>().map_or(false, |y| (1900..=2100).contains(&y)) {
            break;
        }
        parts.push(t.clone());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn parse_se_token(u: &str) -> Option<(i64, i64, String)> {
    // S01E02, S01E02E03 (multi-episode -> first)
    let b = u.as_bytes();
    if b.len() < 5 || b[0] != b'S' {
        return None;
    }
    let mut i = 1;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == 1 {
        return None;
    }
    let season: i64 = u[1..i].parse().ok()?;
    if i >= b.len() || b[i] != b'E' {
        return None;
    }
    let mut j = i + 1;
    while j < b.len() && b[j].is_ascii_digit() {
        j += 1;
    }
    if j == i + 1 {
        return None;
    }
    let episode: i64 = u[i + 1..j].parse().ok()?;
    Some((season, episode, u.to_string()))
}

fn parse_resolution(u: &str) -> Option<String> {
    const RES: &[(&str, &str)] = &[
        ("2160P", "2160p"), ("1080P", "1080p"), ("720P", "720p"), ("480P", "480p"),
        ("4320P", "4320p"), ("360P", "360p"), ("4K", "2160p"), ("8K", "4320p"),
    ];
    RES.iter().find(|(k, _)| lower_ascii_eq(u, k)).map(|(_, v)| v.to_string())
}

fn parse_codec(u: &str) -> Option<String> {
    const CODECS: &[(&str, &str)] = &[
        ("X265", "HEVC"), ("H265", "HEVC"), ("HEVC", "HEVC"),
        ("X264", "H.264"), ("H264", "H.264"), ("H.264", "H.264"), ("AVC", "H.264"),
        ("AV1", "AV1"), ("VP9", "VP9"), ("VP8", "VP8"), ("XVID", "XviD"), ("DIVX", "DivX"),
        ("EAC3", "EAC3"), ("E-AC-3", "EAC3"), ("AC3", "AC3"), ("AAC", "AAC"), ("AAC2", "AAC"),
        ("TRUEHD", "TrueHD"), ("DTS", "DTS"), ("FLAC", "FLAC"), ("MP3", "MP3"), ("OPUS", "Opus"),
        ("HE-AAC", "HE-AAC"), ("AAC.5.1", "AAC"),
    ];
    CODECS.iter().find(|(k, _)| lower_ascii_eq(u, k)).map(|(_, v)| v.to_string())
}

fn parse_hdr(u: &str) -> Option<String> {
    const HDRS: &[(&str, &str)] = &[
        ("HDR10PLUS", "HDR10+"), ("HDR10+", "HDR10+"), ("HDR", "HDR10"), ("DOLBY.VISION", "DV"),
        ("DV", "DV"), ("DOLBYVISION", "DV"), ("HLG", "HLG"), ("SDR", "SDR"),
    ];
    HDRS.iter().find(|(k, _)| lower_ascii_eq(u, k)).map(|(_, v)| v.to_string())
}

fn parse_source(u: &str, tokens: &[String], idx: usize) -> Option<String> {
    const SOURCES: &[&str] = &["BLURAY", "BLU-RAY", "BDRIP", "WEB-DL", "WEBDL", "WEBRIP", "HDTV", "DVDRIP", "BRRIP", "REMUX", "UHD.BLU-RAY"];
    if SOURCES.iter().any(|s| lower_ascii_eq(u, s)) {
        return Some(u.to_uppercase().replace('-', "").replace('.', ""));
    }
    if lower_ascii_eq(u, "WEB") && idx + 1 < tokens.len() {
        let nx = tokens[idx + 1].to_ascii_uppercase();
        if nx == "DL" {
            return Some("WEB-DL".into());
        }
        if nx == "RIP" {
            return Some("WEBRip".into());
        }
    }
    None
}

fn is_season_only_token(u: &str) -> bool {
    u.len() >= 2
        && u.starts_with('S')
        && u[1..].chars().all(|c| c.is_ascii_digit())
}

fn is_tech_token(t: &str) -> bool {
    let u = t.to_ascii_uppercase();
    parse_resolution(&u).is_some()
        || parse_codec(&u).is_some()
        || parse_hdr(&u).is_some()
        || parse_se_token(&u).is_some()
        || is_season_only_token(&u)
        || u == "SEASON"
        || (u.starts_with('E') && u.len() > 1 && u[1..].chars().all(|c| c.is_ascii_digit()))
        || SOURCES.iter().any(|s| lower_ascii_eq(&u, s))
        || lower_ascii_eq(&u, "WEB")
        || extract_imdb_id(t).is_some()
}

const SOURCES: &[&str] = &["BLURAY", "BLU-RAY", "BDRIP", "WEB-DL", "WEBDL", "WEBRIP", "HDTV", "DVDRIP", "BRRIP", "REMUX", "UHD.BLU-RAY"];

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn prov(path: &str) -> ExtractedMeta {
        parse_path(path).meta
    }

    #[test]
    fn movie_basic() {
        let m = prov("Movie.2024.1080p.WEB-DL.x264-GROUP.mkv");
        assert_eq!(m.primary_title.value.as_deref(), Some("Movie"));
        assert_eq!(m.year.value, Some(2024));
        assert_eq!(m.resolution.value.as_deref(), Some("1080p"));
        assert_eq!(m.codec.value.as_deref(), Some("H.264"));
        assert_eq!(m.container.value.as_deref(), Some("mkv"));
        assert_eq!(m.primary_title.provenance, Provenance::Filename);
    }

    #[test]
    fn series_s01e02_variants() {
        for p in [
            "Series.Name.S01E02.720p.HDTV.x264-GRP.mkv",
            "Series Name - S01 E02 - Title.mkv",
        ] {
            let m = prov(p);
            assert!(m.season.value.is_some(), "{p}");
            assert!(m.episode.value.is_some(), "{p}");
            assert_eq!(m.kind.value.as_deref(), Some("episode"));
        }
        let m = prov("Series Name - S01 E02 - Title.mkv");
        assert_eq!(m.season.value, Some(1));
        assert_eq!(m.episode.value, Some(2));
    }

    #[test]
    fn multi_episode() {
        let m = prov("Show.S01E02E03.1080p.mkv");
        assert_eq!(m.season.value, Some(1));
        assert_eq!(m.episode.value, Some(2));
    }

    #[test]
    fn imdb_folder() {
        let m = prov("Movies/tt1234567/Movie.2024.2160p.HDR.mkv");
        assert_eq!(m.imdb_id.value.as_deref(), Some("tt1234567"));
        assert_eq!(m.imdb_id.provenance, Provenance::Folder);
        assert_eq!(m.resolution.value.as_deref(), Some("2160p"));
        assert_eq!(m.hdr.value.as_deref(), Some("HDR10"));
    }

    #[test]
    fn hdr_and_source_tags() {
        let m = prov("Film.2023.2160p.WEB-DL.DV.DTS-HD-GROUP.mkv");
        assert_eq!(m.hdr.value.as_deref(), Some("DV"));
        assert_eq!(m.source.value.as_deref(), Some("WEB-DL"));
    }

    #[test]
    fn malformed_never_panics_and_empty() {
        for p in ["", "   ", "!!?", "...", "x264", ".mkv", "-----------------.mkv"] {
            let r = std::panic::catch_unwind(|| prov(p));
            assert!(r.is_ok(), "panic on {p:?}");
        }
        let m = prov(".mkv");
        assert_eq!(m.primary_title.value, None);
        assert_eq!(m.container.value.as_deref(), Some("mkv"));
    }

    #[test]
    fn provenance_attached() {
        let m = prov("Movie.2024.1080p.WEB-DL.x264-GROUP.mkv");
        assert_eq!(m.year.provenance, Provenance::Filename);
        assert_eq!(m.resolution.provenance, Provenance::Filename);
        // fields never parsed stay unknown
        assert_eq!(m.duration_seconds.value, None);
        assert_eq!(m.duration_seconds.provenance, Provenance::Unknown);
    }

    proptest! {
        #[test]
        fn no_panic_on_random_filenames(s in ".*") {
            let _ = parse_path(&s);
        }
    }
}

pub mod ai;


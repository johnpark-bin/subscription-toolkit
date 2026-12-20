//! 곡 메타데이터 정규화 및 버전 태그 추출(순수 함수).

use std::collections::BTreeSet;
use std::fmt;

use unicode_normalization::UnicodeNormalization;

use crate::music::model::{Service, Track};

/// 감점 대상 버전 태그(서로 다르면 다른 녹음으로 취급한다).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VersionTag {
    /// 라이브 녹음.
    Live,
    /// 리믹스.
    Remix,
    /// 어쿠스틱.
    Acoustic,
    /// 인스트루멘탈.
    Instrumental,
    /// 노래방/MR.
    Karaoke,
    /// 커버.
    Cover,
    /// 배속 상승(sped up / nightcore).
    SpedUp,
    /// 감속(slowed).
    Slowed,
    /// 데모.
    Demo,
    /// 라디오 에딧 등 편집본.
    Edit,
}

impl VersionTag {
    /// 사람이 읽을 근거 문자열에 쓰는 태그 이름.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Remix => "remix",
            Self::Acoustic => "acoustic",
            Self::Instrumental => "instrumental",
            Self::Karaoke => "karaoke",
            Self::Cover => "cover",
            Self::SpedUp => "sped_up",
            Self::Slowed => "slowed",
            Self::Demo => "demo",
            Self::Edit => "edit",
        }
    }
}

impl fmt::Display for VersionTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 비교를 위해 정규화한 곡 메타데이터.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedTrack {
    /// 수식어를 떼어낸 본제목(NFKC, 소문자, 구두점 제거, 공백 정리).
    pub main_title: String,
    /// 분리·정규화된 아티스트 목록(제목 내 `feat.` 아티스트 포함).
    pub artists: Vec<String>,
    /// 원본 아티스트별 정규화 별칭 묶음(예: `Ryūichi (坂本龍一)` → `[ryūichi, 坂本龍一]`).
    pub artist_groups: Vec<Vec<String>>,
    /// 정규화된 앨범명(없으면 `None`).
    pub album: Option<String>,
    /// 제목/수식어에서 뽑은 감점 대상 버전 태그 집합.
    pub version_tags: BTreeSet<VersionTag>,
    /// 비감점 수식어 감지 여부(`remaster` 등, 디버그/테스트용).
    pub is_remaster: bool,
}

/// 곡 메타데이터를 정규화한다.
pub fn normalize_track(track: &Track) -> NormalizedTrack {
    let mut raw_title = nfkc_lower(&track.title);
    let mut raw_artists: Vec<String> = track
        .artists
        .iter()
        .flat_map(|a| split_artists(&strip_channel_suffix(&nfkc_lower(a))))
        .collect();

    // YouTube 영상형 제목 "아티스트 - 제목" 분리: 아티스트가 비었거나 채널명과 일치할 때만 분리한다.
    if let Some((left, right)) = split_video_artist_title(&raw_title, &raw_artists) {
        if raw_artists.is_empty() {
            raw_artists.extend(split_artists(&strip_channel_suffix(&left)));
        }
        raw_title = right;
    }

    let (base_title, modifiers) = split_title_modifiers(&raw_title);
    let mut version_tags = BTreeSet::new();
    let mut is_remaster = false;

    for modifier in modifiers {
        let feat_artists = extract_featured_artists(&modifier);
        if !feat_artists.is_empty() {
            raw_artists.extend(feat_artists);
            continue;
        }
        if contains_word_or_phrase(&modifier, "remaster")
            || contains_word_or_phrase(&modifier, "remastered")
        {
            is_remaster = true;
        }
        extract_version_tags(&modifier, &mut version_tags);
    }

    // 본제목 안에 괄호 없이 "feat. X"가 남아 있으면 분리한다.
    let (clean_title, inline_feats) = strip_inline_feat(&base_title);
    raw_artists.extend(inline_feats);

    let main_title = normalize_text(&clean_title);

    // 아티스트 중복 제거(순서 유지). `아이유(IU)` 같은 괄호 별칭은 본명과 별칭을 모두 남긴다.
    // 같은 본명을 가진 항목은 하나의 별칭 묶음으로 합쳐 비교 시 최댓값을 쓸 수 있게 한다.
    let mut artists = Vec::new();
    let mut artist_groups: Vec<Vec<String>> = Vec::new();
    for artist in raw_artists {
        let base = normalize_text(&strip_parenthetical_alias(&artist));
        let mut group: Vec<String> = Vec::new();
        if !base.is_empty() {
            if !artists.contains(&base) {
                artists.push(base.clone());
            }
            group.push(base.clone());
        }
        for alias in extract_parenthetical_aliases(&artist) {
            let norm = normalize_text(&strip_parenthetical_alias(&alias));
            if !norm.is_empty() {
                if !artists.contains(&norm) {
                    artists.push(norm.clone());
                }
                if !group.contains(&norm) {
                    group.push(norm);
                }
            }
        }
        if !group.is_empty() {
            if let Some(existing) = artist_groups
                .iter_mut()
                .find(|existing| existing.iter().any(|name| group.contains(name)))
            {
                for name in group {
                    if !existing.contains(&name) {
                        existing.push(name);
                    }
                }
            } else {
                artist_groups.push(group);
            }
        }
    }

    let album = track
        .album
        .as_deref()
        .map(|a| {
            let (base, _) = split_title_modifiers(&nfkc_lower(a));
            normalize_text(&base)
        })
        .filter(|a| !a.is_empty());

    NormalizedTrack {
        main_title,
        artists,
        artist_groups,
        album,
        version_tags,
        is_remaster,
    }
}

/// 대상 서비스에서 사용할 검색어 목록(최대 2개, Spotify는 ISRC가 있으면 선행).
pub fn search_queries(source: &Track, target: Service) -> Vec<String> {
    let norm = normalize_track(source);
    let mut queries = Vec::new();

    if target == Service::Spotify
        && let Some(isrc) = source
            .isrc
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        queries.push(format!("isrc:{isrc}"));
    }

    let first_artist = source
        .artists
        .first()
        .map(|a| normalize_text(&strip_channel_suffix(&nfkc_lower(a))))
        .filter(|a| !a.is_empty());

    let main_title = if norm.main_title.is_empty() {
        normalize_text(&nfkc_lower(&source.title))
    } else {
        norm.main_title
    };

    if let Some(artist) = first_artist
        && !main_title.is_empty()
    {
        queries.push(format!("{artist} {main_title}"));
    }
    if !main_title.is_empty() && !queries.iter().any(|q| q == &main_title) {
        queries.push(main_title);
    }

    if target == Service::YtMusic {
        queries.truncate(2);
    }
    queries
}

fn nfkc_lower(input: &str) -> String {
    input.nfkc().collect::<String>().to_lowercase()
}

/// 괄호 안 별칭 조각을 추출한다(예: `아이유(IU)` → `IU`, `BTS (방탄소년단)` → `방탄소년단`).
fn extract_parenthetical_aliases(artist: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for ch in artist.chars() {
        match ch {
            '(' | '[' | '{' => {
                if depth == 0 {
                    current.clear();
                } else {
                    current.push(ch);
                }
                depth += 1;
            }
            ')' | ']' | '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    let trimmed = current.trim();
                    if !trimmed.is_empty() {
                        out.push(trimmed.to_string());
                    }
                    current.clear();
                } else {
                    current.push(ch);
                }
            }
            _ if depth > 0 => current.push(ch),
            _ => {}
        }
    }
    out
}

/// 제목의 기본형과 괄호/대괄호 별칭을 정규화해 비교 후보로 돌려준다.
///
/// 예: `붐바야(Boombayah)` → `["붐바야", "boombayah"]`.
pub fn title_variants(raw_title: &str) -> Vec<String> {
    let lower = nfkc_lower(raw_title);
    let (base, modifiers) = split_title_modifiers(&lower);
    let base = base.trim().to_string();
    let mut out = Vec::new();
    let mut candidates = vec![(base.clone(), true)];
    for modifier in modifiers {
        candidates.push((modifier, false));
    }
    for (text, is_base) in candidates {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        if !is_base && (!extract_featured_artists(text).is_empty() || looks_like_modifier(text)) {
            continue;
        }
        let norm = normalize_text(text);
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    if out.is_empty() {
        let norm = normalize_text(&lower);
        if !norm.is_empty() {
            out.push(norm);
        }
    }
    out
}

fn strip_parenthetical_alias(artist: &str) -> String {
    let mut out = String::with_capacity(artist.len());
    let mut depth = 0usize;
    for ch in artist.chars() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        artist.trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn strip_channel_suffix(artist: &str) -> String {
    let trimmed = artist.trim();
    if let Some(stripped) = trimmed.strip_suffix(" - topic") {
        return stripped.trim().to_string();
    }
    if let Some(stripped) = trimmed.strip_suffix("vevo")
        && stripped.trim().len() >= 2
    {
        return stripped.trim().to_string();
    }
    trimmed.to_string()
}

fn split_video_artist_title(title: &str, artists: &[String]) -> Option<(String, String)> {
    let (left, right) = title.split_once(" - ")?;
    let left_norm = normalize_text(&strip_channel_suffix(left));
    let right_norm = right.trim();
    if left_norm.is_empty() || right_norm.is_empty() {
        return None;
    }
    // 오른편(괄호 수식어 제외)이 버전/리마스터 수식어면 "제목 - Remastered"이므로 분리하지 않는다.
    let (right_base, _) = split_title_modifiers(right_norm);
    if looks_like_modifier(right_base.trim()) {
        return None;
    }
    if artists.is_empty() {
        return Some((left.trim().to_string(), right_norm.to_string()));
    }
    let matches_artist = artists.iter().any(|a| {
        let a_norm = normalize_text(a);
        !a_norm.is_empty() && (a_norm == left_norm || left_norm.contains(&a_norm))
    });
    if matches_artist {
        Some((left.trim().to_string(), right_norm.to_string()))
    } else {
        None
    }
}

fn split_title_modifiers(title: &str) -> (String, Vec<String>) {
    let mut main = String::new();
    let mut modifiers = Vec::new();
    let mut current = String::new();
    let mut depth: usize = 0;

    for ch in title.chars() {
        match ch {
            '(' | '[' | '{' => {
                if depth == 0 {
                    main.push(' ');
                } else {
                    current.push(ch);
                }
                depth += 1;
            }
            ')' | ']' | '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    let trimmed = current.trim().to_string();
                    if !trimmed.is_empty() {
                        modifiers.push(trimmed);
                    }
                    current.clear();
                } else {
                    current.push(ch);
                }
            }
            _ => {
                if depth > 0 {
                    current.push(ch);
                } else {
                    main.push(ch);
                }
            }
        }
    }
    if !current.trim().is_empty() {
        main.push(' ');
        main.push_str(current.trim());
    }

    // 대시 뒤 수식어 분리: 예 "title - remastered 2011", "title - live at wembley"
    let parts: Vec<&str> = main.split(" - ").collect();
    if parts.len() > 1 {
        let mut kept = vec![parts[0].trim()];
        for part in &parts[1..] {
            let trimmed = part.trim();
            if looks_like_modifier(trimmed) {
                modifiers.push(trimmed.to_string());
            } else {
                kept.push(trimmed);
            }
        }
        main = kept.join(" - ");
    }

    (main, modifiers)
}

fn looks_like_modifier(text: &str) -> bool {
    const HINTS: &[&str] = &[
        "remaster",
        "remastered",
        "official",
        "video",
        "audio",
        "lyric",
        "lyrics",
        "mv",
        "m/v",
        "visualizer",
        "live",
        "remix",
        "acoustic",
        "instrumental",
        "karaoke",
        "cover",
        "sped up",
        "speed up",
        "slowed",
        "nightcore",
        "demo",
        "edit",
        "radio edit",
        "deluxe",
        "bonus",
        "mono",
        "stereo",
        "version",
        "ver.",
        "ver ",
        "feat",
        "ft.",
        "featuring",
        "extended",
        "mix",
        "anniversary",
        "edition",
    ];
    let lower = text.trim();
    HINTS.iter().any(|hint| lower.contains(hint))
}

fn extract_featured_artists(modifier: &str) -> Vec<String> {
    let trimmed = modifier.trim();
    let rest = trimmed
        .strip_prefix("featuring ")
        .or_else(|| trimmed.strip_prefix("feat. "))
        .or_else(|| trimmed.strip_prefix("feat "))
        .or_else(|| trimmed.strip_prefix("ft. "))
        .or_else(|| trimmed.strip_prefix("ft "))
        .or_else(|| trimmed.strip_prefix("with "));
    match rest {
        Some(names) => split_artists(names),
        None => Vec::new(),
    }
}

fn strip_inline_feat(title: &str) -> (String, Vec<String>) {
    for marker in [
        " featuring ",
        " feat. ",
        " feat ",
        " ft. ",
        " ft ",
        " with ",
    ] {
        if let Some(idx) = title.find(marker) {
            let head = title[..idx].to_string();
            let tail = &title[idx + marker.len()..];
            return (head, split_artists(tail));
        }
    }
    (title.to_string(), Vec::new())
}

fn split_artists(raw: &str) -> Vec<String> {
    let mut normalized = raw
        .replace(" feat. ", "\x1f")
        .replace(" feat ", "\x1f")
        .replace(" featuring ", "\x1f")
        .replace(" ft. ", "\x1f")
        .replace(" ft ", "\x1f")
        .replace(" with ", "\x1f")
        .replace(" and ", "\x1f")
        .replace(" x ", "\x1f")
        .replace(" × ", "\x1f");
    normalized = normalized.replace(['&', ',', ';'], "\x1f");
    normalized
        .split('\x1f')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn extract_version_tags(modifier: &str, tags: &mut BTreeSet<VersionTag>) {
    if contains_word_or_phrase(modifier, "live")
        && !contains_word_or_phrase(modifier, "alive")
        && !contains_word_or_phrase(modifier, "deliver")
    {
        tags.insert(VersionTag::Live);
    }
    if contains_word_or_phrase(modifier, "remix") || contains_word_or_phrase(modifier, "rmx") {
        tags.insert(VersionTag::Remix);
    }
    if contains_word_or_phrase(modifier, "acoustic")
        || contains_word_or_phrase(modifier, "unplugged")
    {
        tags.insert(VersionTag::Acoustic);
    }
    if contains_word_or_phrase(modifier, "instrumental")
        || contains_word_or_phrase(modifier, "inst")
    {
        tags.insert(VersionTag::Instrumental);
    }
    if contains_word_or_phrase(modifier, "karaoke")
        || contains_word_or_phrase(modifier, "노래방")
        || contains_word_or_phrase(modifier, "mr")
    {
        tags.insert(VersionTag::Karaoke);
    }
    if contains_word_or_phrase(modifier, "cover") || contains_word_or_phrase(modifier, "커버") {
        tags.insert(VersionTag::Cover);
    }
    if contains_word_or_phrase(modifier, "sped up")
        || contains_word_or_phrase(modifier, "speed up")
        || contains_word_or_phrase(modifier, "nightcore")
    {
        tags.insert(VersionTag::SpedUp);
    }
    if contains_word_or_phrase(modifier, "slowed") {
        tags.insert(VersionTag::Slowed);
    }
    if contains_word_or_phrase(modifier, "demo") {
        tags.insert(VersionTag::Demo);
    }
    if contains_word_or_phrase(modifier, "radio edit")
        || (contains_word_or_phrase(modifier, "edit")
            && !contains_word_or_phrase(modifier, "edition"))
    {
        tags.insert(VersionTag::Edit);
    }
}

fn contains_word_or_phrase(haystack: &str, needle: &str) -> bool {
    let h_tokens: Vec<&str> = haystack
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let n_tokens: Vec<&str> = needle
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    if n_tokens.is_empty() || n_tokens.len() > h_tokens.len() {
        return false;
    }
    h_tokens
        .windows(n_tokens.len())
        .any(|window| window == n_tokens.as_slice())
}

/// 구두점을 공백으로 바꾸고 중복 공백을 합친다.
pub(crate) fn normalize_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::model::{TrackKey, TrackKind};

    fn mk_track(title: &str, artists: &[&str], album: Option<&str>) -> Track {
        Track {
            key: TrackKey::spotify("abc123").expect("키"),
            title: title.into(),
            artists: artists.iter().map(|s| (*s).to_string()).collect(),
            album: album.map(ToString::to_string),
            duration_ms: Some(200_000),
            isrc: None,
            kind: TrackKind::Song,
            added_at: None,
            play_count: None,
        }
    }

    #[test]
    fn strips_parenthetical_artist_aliases() {
        let track = normalize_track(&mk_track("Spring Day", &["BTS (방탄소년단)"], None));
        assert_eq!(track.artists, vec!["bts", "방탄소년단"]);
    }

    #[test]
    fn normalizes_remaster_and_video_markers_without_version_penalty() {
        let remaster = normalize_track(&mk_track("Song Title - Remastered 2011", &["Band"], None));
        assert_eq!(remaster.main_title, "song title");
        assert!(remaster.version_tags.is_empty());
        assert!(remaster.is_remaster);

        let video = normalize_track(&mk_track(
            "Band - Song Title (Official Video) [MV]",
            &["BandVEVO"],
            None,
        ));
        assert_eq!(video.main_title, "song title");
        assert_eq!(video.artists, vec!["band"]);
        assert!(video.version_tags.is_empty());
    }

    #[test]
    fn extracts_featured_artists_and_splits_delimiters() {
        let track = normalize_track(&mk_track(
            "Track (feat. Guest A & Guest B)",
            &["Main Artist - Topic"],
            None,
        ));
        assert_eq!(track.main_title, "track");
        assert_eq!(track.artists, vec!["main artist", "guest a", "guest b"]);
    }

    #[test]
    fn detects_version_tags() {
        let live = normalize_track(&mk_track("Song (Live at Wembley)", &["A"], None));
        assert!(live.version_tags.contains(&VersionTag::Live));

        let remix = normalize_track(&mk_track("Song - Club Remix", &["A"], None));
        assert!(remix.version_tags.contains(&VersionTag::Remix));

        let karaoke = normalize_track(&mk_track("Song (노래방 MR)", &["A"], None));
        assert!(karaoke.version_tags.contains(&VersionTag::Karaoke));

        let sped = normalize_track(&mk_track("Song (sped up)", &["A"], None));
        assert!(sped.version_tags.contains(&VersionTag::SpedUp));
    }

    #[test]
    fn search_queries_follow_spec() {
        let mut t = mk_track("Hello (Remastered 2020)", &["Artist A", "Artist B"], None);
        assert_eq!(
            search_queries(&t, Service::YtMusic),
            vec!["artist a hello", "hello"]
        );

        t.isrc = Some("USSM11906291".into());
        assert_eq!(
            search_queries(&t, Service::Spotify),
            vec!["isrc:USSM11906291", "artist a hello", "hello"]
        );
    }
}

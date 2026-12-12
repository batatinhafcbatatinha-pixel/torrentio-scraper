use std::{cmp::Ordering, collections::HashMap, sync::LazyLock};

use regex::Regex;

use crate::{
    domain::config::Config,
    domain::filter::{Quality, quality_label},
    domain::languages,
    domain::stream::Stream,
    domain::title_helper::{extract_seeders, extract_size},
    providers,
};

pub const SORT_KEY: &str = "sort";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortOrder {
    #[default]
    QualitySeeders,
    QualitySize,
    QualitySmallest,
    Seeders,
    Size,
}

impl SortOrder {
    pub fn parse(value: &str) -> Self {
        match value.to_lowercase().as_str() {
            "seeders" => Self::Seeders,
            "size" => Self::Size,
            "qualitysmallest" => Self::QualitySmallest,
            "qualitysize" => Self::QualitySize,
            _ => Self::QualitySeeders,
        }
    }

    fn limit_bucket(self, stream: &Stream) -> String {
        match self {
            Self::QualitySeeders | Self::QualitySize => extract_quality(&stream.name),
            Self::QualitySmallest => compact_resolution(&stream.name).to_string(),
            Self::Seeders | Self::Size => String::new(),
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::QualitySeeders => "quality",
            Self::QualitySize => "qualitysize",
            Self::QualitySmallest => "qualitysmallest",
            Self::Seeders => "seeders",
            Self::Size => "size",
        }
    }
}

pub struct SortOption {
    pub key: &'static str,
    pub description: &'static str,
}

pub const SORT_OPTIONS: &[SortOption] = &[
    SortOption { key: "quality", description: "By quality then seeders" },
    SortOption { key: "qualitysize", description: "By quality then size" },
    SortOption { key: "qualitysmallest", description: "By resolution then smallest file (slow connections)" },
    SortOption { key: "seeders", description: "By seeders" },
    SortOption { key: "size", description: "By size" },
];

static RESOLUTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+p").expect("valid regex"));
static HDR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"HDR|DV").expect("valid regex"));
static EIGHT_K: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)8k").expect("valid regex"));
static FOUR_K: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)4k|uhd").expect("valid regex"));

pub fn sort_streams(streams: Vec<Stream>, config: &Config) -> Vec<Stream> {
    let preferences = config.preferences();
    let languages = Some(preferences.languages.as_slice())
        .filter(|languages| languages.first().is_some_and(|first| first != "english"));
    let Some(languages) = languages else {
        return apply_limit(sort_group(streams, config), config);
    };
    let (with_language, without_language): (Vec<Stream>, Vec<Stream>) =
        streams.into_iter().partition(|stream| languages::contains_language(&stream.title, languages));
    let mut sorted = sort_group(with_language, config);
    sorted.extend(sort_group(without_language, config));
    apply_limit(sorted, config)
}

fn sort_group(streams: Vec<Stream>, config: &Config) -> Vec<Stream> {
    let sorted = filter_by_seeders(streams, config);
    match config.preferences().sort {
        SortOrder::QualitySmallest => {
            let mut streams = sorted;
            // No network probes: size is the fallback for releases of the same title.
            let by_bitrate = streams.iter().all(|stream| duration_seconds(stream).is_some());
            streams.sort_by_cached_key(|stream| {
                let size = stream.behavior_hints.as_ref().and_then(|hints| hints.video_size)
                    .filter(|size| *size > 0).map_or_else(|| extract_size(&stream.title), |size| size as u64);
                let cost = if by_bitrate {
                    ((size as f64 * 8.0) / duration_seconds(stream).unwrap_or(1.0)).ceil() as u64
                } else { size };
                let title = stream.title.to_ascii_lowercase();
                let efficient_web = (title.contains("web-dl") || title.contains("webdl") || title.contains("webrip"))
                    && ["hevc", "h265", "h.265", "x265", "av1"].iter().any(|codec| title.contains(codec));
                (std::cmp::Reverse(compact_resolution(&stream.name)), size == 0, cost,
                    title.contains("remux"), !efficient_web)
            });
            streams
        }
        SortOrder::Seeders => sorted,
        SortOrder::Size => sort_by_size(sorted),
        SortOrder::QualitySize => sort_by_quality(sorted, true),
        SortOrder::QualitySeeders => sort_by_quality(sorted, false),
    }
}

fn apply_limit(mut streams: Vec<Stream>, config: &Config) -> Vec<Stream> {
    let preferences = config.preferences();
    let Some(limit) = preferences.limit else {
        return streams;
    };
    if streams.len() <= limit {
        return streams;
    }
    if matches!(preferences.sort, SortOrder::Seeders | SortOrder::Size) {
        streams.truncate(limit);
        return streams;
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    streams
        .into_iter()
        .filter(|stream| {
            let count = counts.entry(preferences.sort.limit_bucket(stream)).or_default();
            *count += 1;
            *count <= limit
        })
        .collect()
}

fn filter_by_seeders(streams: Vec<Stream>, config: &Config) -> Vec<Stream> {
    let minimum = config.preferences().min_seeders;
    if minimum == 0 || providers::has_moch_configured(config) {
        return streams;
    }
    streams.into_iter().filter(|stream| extract_seeders(&stream.title) >= minimum).collect()
}

fn sort_by_size(streams: Vec<Stream>) -> Vec<Stream> {
    let mut keyed: Vec<(u64, Stream)> =
        streams.into_iter().map(|stream| (extract_size(&stream.title), stream)).collect();
    keyed.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    keyed.into_iter().map(|(_, stream)| stream).collect()
}

fn sort_by_quality(streams: Vec<Stream>, nested_by_size: bool) -> Vec<Stream> {
    let mut groups: Vec<(String, Vec<Stream>)> = Vec::new();
    for stream in streams {
        let quality = extract_quality(&stream.name);
        match groups.iter_mut().find(|(key, _)| *key == quality) {
            Some((_, members)) => members.push(stream),
            None => groups.push((quality, vec![stream])),
        }
    }
    groups.sort_by(|(a, _), (b, _)| compare_qualities(a, b));
    groups.into_iter().flat_map(|(_, members)| if nested_by_size { sort_by_size(members) } else { members }).collect()
}

// Optional extension explicitly in seconds; never guess duration units.
fn duration_seconds(stream: &Stream) -> Option<f64> {
    stream.behavior_hints.as_ref()?.extra.get("durationSeconds")?.as_f64()
        .filter(|duration| duration.is_finite() && *duration > 0.0)
}

fn compact_resolution(name: &str) -> u32 {
    let label = quality_label(name).unwrap_or_default();
    if let Some(resolution) = RESOLUTION.find(label) {
        leading_integer(resolution.as_str()).unwrap_or(0)
    } else if EIGHT_K.is_match(label) {
        4320
    } else if FOUR_K.is_match(label) {
        2160
    } else {
        0
    }
}

fn resolution_of(quality: &str) -> Option<u32> {
    RESOLUTION.is_match(quality).then(|| leading_integer(quality)).flatten()
}

fn leading_integer(text: &str) -> Option<u32> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|value| *value != 0)
}

fn compare_qualities(a: &str, b: &str) -> Ordering {
    match (resolution_of(a), resolution_of(b)) {
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => compare_utf16(a, b),
    }
}

fn compare_utf16(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn extract_quality(name: &str) -> String {
    let description = quality_label(name);
    let with_hdr_score = |resolution: &str| {
        if description.is_some_and(|text| HDR.is_match(text)) {
            resolution.replace("0p", "1p")
        } else {
            resolution.to_owned()
        }
    };
    let Some(description) = description else {
        return "undefined".to_owned();
    };
    if let Some(found) = RESOLUTION.find(description) {
        with_hdr_score(found.as_str())
    } else if EIGHT_K.is_match(description) {
        with_hdr_score("4320p")
    } else if FOUR_K.is_match(description) {
        with_hdr_score("2060p")
    } else if Quality::Cam.matches(Some(description), None) {
        Quality::Cam.label().to_owned()
    } else if Quality::Other.matches(Some(description), None) {
        Quality::Other.label().to_owned()
    } else {
        description.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(name: &str, title: &str) -> Stream {
        Stream { name: name.to_owned(), title: title.to_owned(), ..Stream::default() }
    }

    #[test]
    fn public_quality_matches_multiline_labels() {
        for label in ["4k", "1080p", "720p", "4k HDR"] {
            let public = format!("Torrentio {label}");
            let local = format!("Torrentio\n{label}");
            assert_eq!(extract_quality(&public), extract_quality(&local));
            assert_eq!(compact_resolution(&public), compact_resolution(&local));
        }
        assert!(Quality::FourK.matches(quality_label("Torrentio 4k HDR"), None));
        assert!(Quality::P1080.matches(quality_label("Torrentio 1080p"), None));
        assert_eq!(quality_label("Torrentio Fork"), None);
    }

    #[test]
    fn extracts_quality_buckets() {
        assert_eq!(extract_quality("Torrentio\n1080p"), "1080p");
        assert_eq!(extract_quality("Torrentio\n1080p HDR"), "1081p");
        assert_eq!(extract_quality("Torrentio\n4k"), "2060p");
        assert_eq!(extract_quality("Torrentio\nBluRay"), Quality::Other.label());
        assert_eq!(extract_quality("Torrentio\nCAM"), Quality::Cam.label());
    }

    #[test]
    fn compact_files_group_4k_labels_and_put_unknown_size_last() {
        let streams = vec![
            stream("T\n4k HDR", "💾 20 GB"),
            stream("T\n720p", "💾 1 GB"),
            stream("T\n2160p", "missing"),
            stream("T\n2160p", "💾 4 GB"),
        ];
        let sorted = sort_streams(streams, &Config::parse("sort=qualitysmallest"));
        let titles: Vec<_> = sorted.iter().map(|stream| stream.title.as_str()).collect();
        assert_eq!(titles, ["💾 4 GB", "💾 20 GB", "missing", "💾 1 GB"]);
    }

    #[test]
    fn compact_sort_uses_measured_bitrate_when_all_durations_are_known() {
        let with_duration = |size, seconds| {
            let mut item = stream("T\n2160p", "release");
            item.behavior_hints = Some(crate::domain::stream::BehaviorHints {
                video_size: Some(size),
                extra: serde_json::from_value(serde_json::json!({"durationSeconds": seconds})).unwrap(),
                ..Default::default()
            });
            item
        };
        let sorted = sort_streams(vec![with_duration(1000, 10), with_duration(2000, 100)], &Config::parse("sort=qualitysmallest"));
        assert_eq!(sorted[0].behavior_hints.as_ref().unwrap().video_size, Some(2000));
    }

    #[test]
    fn compact_sort_prefers_efficient_web_over_remux_at_equal_size() {
        let sorted = sort_streams(vec![
            stream("T\n4K", "REMUX 💾 4 GB"),
            stream("T\n2160p", "WEB-DL HEVC 💾 4 GB"),
        ], &Config::parse("sort=qualitysmallest|limit=1"));
        assert_eq!(sorted.len(), 1);
        assert!(sorted[0].title.contains("WEB-DL"));
    }

    #[test]
    fn compact_sort_respects_minimum_seeders() {
        let sorted = sort_streams(vec![
            stream("T\n4K", "👤 0 💾 1 GB"),
            stream("T\n2160p", "👤 10 💾 4 GB"),
        ], &Config::parse("sort=qualitysmallest|minseeders=2"));
        assert_eq!(sorted.len(), 1);
        assert!(sorted[0].title.contains("4 GB"));
    }

    #[test]
    fn higher_resolution_sorts_first() {
        let config = Config::parse("");
        let streams = vec![
            stream("T\n720p", "a\n👤 9 ⚙️ x"),
            stream("T\n1080p", "b\n👤 9 ⚙️ x"),
            stream("T\n4k", "c\n👤 9 ⚙️ x"),
        ];
        let names: Vec<String> = sort_streams(streams, &config).into_iter().map(|stream| stream.title).collect();
        assert_eq!(names, vec!["c\n👤 9 ⚙️ x", "b\n👤 9 ⚙️ x", "a\n👤 9 ⚙️ x"]);
    }

    #[test]
    fn limit_applies_per_quality() {
        let config = Config::parse("limit=1");
        let streams = vec![stream("T\n1080p", "a\n👤 9"), stream("T\n1080p", "b\n👤 9"), stream("T\n720p", "c\n👤 9")];
        assert_eq!(sort_streams(streams, &config).len(), 2);
    }

    #[test]
    fn limit_applies_per_quality_across_language_groups() {
        let config = Config::parse("language=portuguese|limit=2");
        let streams = vec![
            stream("T\n1080p", "a\n👤 9\n🇵🇹"),
            stream("T\n1080p", "b\n👤 9"),
            stream("T\n1080p", "c\n👤 9"),
            stream("T\n720p", "d\n👤 9"),
            stream("T\n720p", "e\n👤 9\n🇵🇹"),
            stream("T\n720p", "f\n👤 9\n🇵🇹"),
        ];
        let titles: Vec<String> = sort_streams(streams, &config).into_iter().map(|stream| stream.title).collect();
        assert_eq!(titles.len(), 4);
        assert!(titles[0].starts_with('a') && titles[1].starts_with('e') && titles[2].starts_with('f'));
    }

    #[test]
    fn low_seeder_streams_are_kept_by_default() {
        let config = Config::parse("");
        let streams: Vec<Stream> = (0..10).map(|index| stream("T\n720p", &format!("{index}\n👤 0"))).collect();
        assert_eq!(sort_streams(streams, &config).len(), 10);
    }

    #[test]
    fn min_seeders_hides_streams_below_the_minimum() {
        let config = Config::parse("minseeders=5");
        let streams = vec![stream("T\n720p", "a\n👤 5"), stream("T\n720p", "b\n👤 4"), stream("T\n720p", "c\n👤 0")];
        assert_eq!(sort_streams(streams, &config).len(), 1);
    }

    #[test]
    fn min_seeders_applies_before_language_priority_and_limit() {
        let config = Config::parse("language=portuguese|minseeders=5|limit=1");
        let streams = vec![
            stream("T\n1080p", "a\n👤 2\n🇵🇹"),
            stream("T\n1080p", "b\n👤 9\n🇵🇹"),
            stream("T\n1080p", "c\n👤 9"),
            stream("T\n720p", "d\n👤 0"),
            stream("T\n720p", "e\n👤 9"),
        ];
        let titles: Vec<String> = sort_streams(streams, &config).into_iter().map(|stream| stream.title).collect();
        assert_eq!(titles.len(), 2);
        assert!(titles[0].starts_with('b') && titles[1].starts_with('e'));
    }

    #[test]
    fn min_seeders_is_ignored_with_a_debrid_key() {
        let config = Config::parse("realdebrid=abcdefghijklmnopqrstuvwxyz|minseeders=5");
        let streams = vec![stream("T\n720p", "a\n👤 5"), stream("T\n720p", "b\n👤 0")];
        assert_eq!(sort_streams(streams, &config).len(), 2);
    }
}

//! Public catalog input only: preferences and credentials never leave this server.
use std::time::Duration;
use async_trait::async_trait;
use anyhow::{bail, ensure};
use moka::future::Cache;
use serde::Deserialize;
use crate::domain::{TorrentRepository, models::{Record, TorrentRow, FileRow}, stream::Stream};

pub struct PublicSource {
    base: url::Url,
    client: reqwest::Client,
    torrents: Cache<String, TorrentRow>,
    files: Cache<String, Vec<FileRow>>,
}

#[derive(Deserialize)]
struct Response { streams: Vec<Stream> }

impl PublicSource {
    pub fn new(base: &str) -> anyhow::Result<Self> {
        let mut base = url::Url::parse(base)?;
        ensure!(matches!(base.scheme(), "https" | "http") && base.host_str().is_some(), "Invalid catalog URL");
        ensure!(base.username().is_empty() && base.password().is_none() && base.query().is_none() && base.fragment().is_none(), "Use a catalog base URL without credentials or query");
        if !base.path().ends_with('/') { base.set_path(&format!("{}/", base.path())); }
        Ok(Self {
            base,
            client: reqwest::Client::builder().timeout(Duration::from_secs(20))
                .user_agent("TorrentioFork/0.1").build()?,
            torrents: Cache::builder().max_capacity(10000).time_to_live(Duration::from_secs(86400)).build(),
            files: Cache::builder().max_capacity(10000).time_to_live(Duration::from_secs(86400)).build(),
        })
    }

    fn endpoint(&self, kind: &str, id: &str) -> anyhow::Result<url::Url> {
        ensure!(matches!(kind, "movie" | "series" | "anime"), "Unsupported content type");
        let valid = if id.starts_with("tt") {
            id[2..].split(':').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        } else if let Some(id) = id.strip_prefix("kitsu:") {
            id.split(':').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        } else { false };
        ensure!(valid && id.len() <= 100, "Invalid content ID");
        let mut endpoint = self.base.clone();
        endpoint.path_segments_mut().map_err(|_| anyhow::anyhow!("Invalid base URL"))?
            .pop_if_empty().extend(["stream", kind, &format!("{id}.json")]);
        Ok(endpoint)
    }

    async fn fetch_catalog(&self, kind: &str, id: &str) -> anyhow::Result<Vec<Stream>> {
        let mut response = self.client.get(self.endpoint(kind, id)?).send().await?.error_for_status()?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(body.len() + chunk.len() <= 8 * 1024 * 1024, "Catalog response exceeds limit");
            body.extend_from_slice(&chunk);
        }
        let data: Response = serde_json::from_slice(&body)?;
        Ok(data.streams)
    }

    async fn remember(&self, streams: &mut Vec<Stream>, kind: &str, id: &str) {
        // A catalog response cannot make this server follow arbitrary media URLs.
        streams.retain(|s| s.url.is_none() && s.info_hash.as_ref().is_some_and(|h|
            h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit())));
        for s in streams {
            let hash = s.info_hash.clone().unwrap();
            let filename = s.behavior_hints.as_ref().and_then(|h| h.filename.clone())
                .unwrap_or_else(|| s.title.lines().next().unwrap_or("").to_owned());
            self.torrents.insert(hash.clone(), TorrentRow {
                info_hash: hash.clone(), provider: "public".into(), torrent_id: None,
                title: filename.clone(), size: s.behavior_hints.as_ref().and_then(|h| h.video_size),
                kind: kind.into(), upload_date: chrono::Utc::now(), seeders: None,
                trackers: s.sources.as_ref().map(|v| v.iter().filter_map(|s| s.strip_prefix("tracker:")).collect::<Vec<_>>().join(",")),
                languages: None, resolution: None,
            }).await;
            let mut parts = id.split(':');
            let imdb = parts.next().filter(|v| v.starts_with("tt")).map(str::to_owned);
            let row = FileRow { info_hash: hash.clone(), title: filename, imdb_id: imdb,
                imdb_season: parts.next().and_then(|s| s.parse().ok()),
                imdb_episode: parts.next().and_then(|s| s.parse().ok()) };
            let mut files = self.files.get(&hash).await.unwrap_or_default();
            if !files.iter().any(|f| f.title == row.title) { files.push(row); }
            self.files.insert(hash, files).await;
        }
    }
}

// Cinemeta separates China and Japan. Some No Reservations packs combine
// them as "Asia", shifting Florida through Puerto Rico. The public index
// also mixes seasons. Only accept files naming the requested destination.
fn destination_override(kind: &str, id: &str) -> Option<(&'static str, &'static [&'static str])> {
    if kind != "series" {
        return None;
    }
    match id {
        "tt0475900:2:1" => Some(("tt0475900:2:4", &["china"])),
        "tt0475900:2:2" => Some(("tt0475900:2:2", &["japan"])),
        "tt0475900:2:3" => Some(("tt0475900:2:2", &["south florida", "miami"])),
        "tt0475900:2:4" => Some(("tt0475900:2:3", &["peru"])),
        "tt0475900:2:5" => Some(("tt0475900:2:4", &["quebec", "canada"])),
        "tt0475900:2:6" => Some(("tt0475900:2:5", &["sweden"])),
        "tt0475900:2:7" => Some(("tt0475900:2:6", &["puerto rico"])),
        _ => None,
    }
}

fn retain_destinations(streams: &mut Vec<Stream>, destinations: &[&str]) {
    streams.retain(|stream| {
        let Some(hash) = &stream.info_hash else { return false };
        if stream.url.is_some() || hash.len() != 40 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let file = stream.behavior_hints.as_ref().and_then(|h| h.filename.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| stream.title.lines().next().unwrap_or(""));
        let name = file.rsplit(['/', '\\']).next().unwrap_or("").to_ascii_lowercase();
        let words = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|s| !s.is_empty()).collect::<Vec<_>>();
        let title = format!(" {} ", words.join(" "));
        destinations.iter().any(|place| title.contains(&format!(" {place} ")))
    });
}

#[async_trait]
impl TorrentRepository for PublicSource {
    async fn source_streams(&self, kind: &str, id: &str) -> anyhow::Result<Option<Vec<Stream>>> {
        let mut streams = self.fetch_catalog(kind, id).await?;
        if let Some((alternate, destinations)) = destination_override(kind, id) {
            // Prefer the original endpoint if the upstream mapping is repaired.
            retain_destinations(&mut streams, destinations);
            if streams.is_empty() && alternate != id {
                streams = self.fetch_catalog(kind, alternate).await?;
                retain_destinations(&mut streams, destinations);
            }
        }
        self.remember(&mut streams, kind, id).await;
        Ok(Some(streams))
    }
    async fn torrent(&self, hash: &str) -> anyhow::Result<Option<TorrentRow>> { Ok(self.torrents.get(hash).await) }
    async fn files(&self, hashes: &[String]) -> anyhow::Result<Vec<FileRow>> {
        let mut files = Vec::new();
        for hash in hashes { files.extend(self.files.get(hash).await.unwrap_or_default()); }
        Ok(files)
    }
    async fn imdb_movie_entries(&self, _: &str) -> anyhow::Result<Vec<Record>> { bail!("Public source uses stream requests") }
    async fn imdb_series_entries(&self, _: &str, _: i32, _: i32) -> anyhow::Result<Vec<Record>> { bail!("Public source uses stream requests") }
    async fn kitsu_movie_entries(&self, _: i32) -> anyhow::Result<Vec<Record>> { bail!("Public source uses stream requests") }
    async fn kitsu_series_entries(&self, _: i32, _: i32) -> anyhow::Result<Vec<Record>> { bail!("Public source uses stream requests") }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_reservations_uses_destinations_only_for_the_shifted_episodes() {
        let (alt, places) = destination_override("series", "tt0475900:2:7").unwrap();
        assert_eq!(alt, "tt0475900:2:6");
        let file = |name: &str| Stream {
            title: name.to_owned(), info_hash: Some("a".repeat(40)), ..Default::default()
        };
        let mut streams = vec![file("S02E06.Puerto.Rico.avi"), file("S04E16.Tokyo.mkv"), file("Puerto Rico/S07E16.Cajun.mkv")];
        retain_destinations(&mut streams, places);
        assert_eq!(streams, [file("S02E06.Puerto.Rico.avi")]);
        assert!(destination_override("series", "tt0475900:2:8").is_none());
        assert!(destination_override("series", "tt0475901:2:7").is_none());
        assert!(destination_override("movie", "tt0475900:2:7").is_none());
    }

    #[test]
    fn endpoints_do_not_accept_paths_or_credentials() {
        let source = PublicSource::new("https://example.org").unwrap();
        assert_eq!(source.endpoint("series", "tt123:1:2").unwrap().as_str(), "https://example.org/stream/series/tt123:1:2.json");
        assert!(source.endpoint("movie", "tt123/../../configure").is_err());
        assert!(PublicSource::new("https://user:secret@example.org").is_err());
    }

    #[tokio::test]
    async fn catalog_data_is_sorted_locally_and_metadata_is_available() {
        use axum::{Router, routing::get, Json};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route("/stream/movie/tt123.json", get(|| async {
            Json(serde_json::json!({"streams": [
                {"name":"Torrentio 4k","title":"Movie.2160p.HEVC WEB-DL\n💾 8 GB","infoHash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","fileIdx":0,"behaviorHints":{"videoSize":8000000000_i64}},
                {"name":"Torrentio 4k","title":"Movie.2160p.HEVC WEB-DL\n💾 2 GB","infoHash":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","fileIdx":0,"behaviorHints":{"videoSize":2000000000_i64}},
                {"name":"invalid","title":"remote URL","url":"http://localhost/private"}
            ]}))
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let source = PublicSource::new(&format!("http://{address}")).unwrap();
        let streams = source.source_streams("movie", "tt123").await.unwrap().unwrap();
        assert_eq!(streams.len(), 2);
        let sorted = crate::domain::sort::sort_streams(streams, &crate::domain::config::Config::parse("sort=qualitysmallest"));
        assert_eq!(sorted[0].info_hash.as_deref(), Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
        assert!(source.torrent("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").await.unwrap().is_some());
        server.abort();
    }
}

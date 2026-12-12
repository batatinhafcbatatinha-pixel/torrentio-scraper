use parse_torrent_title::parse;

use crate::domain::models::Record;

/// Drops files whose own name names a different episode than the one requested, when at least one other file confirms
/// the requested episode. The scraper sometimes maps a file to the wrong IMDB episode (`S07E17` ending up on
/// `S02E08`); a confirmed match shows the numbering agrees with IMDB, so the contradicting files are mapping errors.
/// Without a confirmation every file is kept, because the release numbering may legitimately differ from IMDB.
pub fn retain_requested_episode(records: Vec<Record>, season: i32, episode: i32) -> Vec<Record> {
    let verdicts: Vec<Option<bool>> =
        records.iter().map(|record| names_episode(&record.title, season, episode)).collect();
    if !verdicts.contains(&Some(true)) {
        return records;
    }
    records.into_iter().zip(verdicts).filter(|(_, verdict)| *verdict != Some(false)).map(|(record, _)| record).collect()
}

/// `Some(true)` when the file name names the requested episode, `Some(false)` when it names another one and `None`
/// when it does not name both a season and an episode.
fn names_episode(file_title: &str, season: i32, episode: i32) -> Option<bool> {
    let name = file_title.rsplit(['/', '\\']).next().unwrap_or(file_title);
    let parsed = parse(name);
    let seasons = parsed.seasons().filter(|seasons| !seasons.is_empty())?;
    let episodes = parsed.episodes().filter(|episodes| !episodes.is_empty())?;
    Some(seasons.contains(&i64::from(season)) && episodes.contains(&i64::from(episode)))
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::domain::models::TorrentRow;

    fn record(file_title: &str) -> Record {
        Record {
            info_hash: file_title.to_owned(),
            file_index: Some(1),
            title: file_title.to_owned(),
            size: None,
            kitsu_id: None,
            torrent: TorrentRow {
                info_hash: file_title.to_owned(),
                provider: "ThePirateBay".to_owned(),
                torrent_id: None,
                title: "Show - Season pack".to_owned(),
                size: None,
                kind: "series".to_owned(),
                upload_date: Utc::now(),
                seeders: None,
                trackers: None,
                languages: None,
                resolution: None,
            },
        }
    }

    fn titles(records: &[Record]) -> Vec<&str> {
        records.iter().map(|record| record.title.as_str()).collect()
    }

    #[test]
    fn drops_other_episodes_when_one_file_confirms() {
        let records = vec![
            record("Anthony.Bourdain.No.Reservations.S04E17.720p.Spain.mkv"),
            record("Anthony.Bourdain.No.Reservations.S07E17.720p.Holiday.Special.mkv"),
            record("2-08 US Mexico Border.avi"),
            record(
                "Anthony Bourdain/No Reservations/Season 2/Anthony Bourdain- No Reservations - S02E08 - Mexico & US Border.avi",
            ),
        ];
        let kept = retain_requested_episode(records, 2, 8);
        assert_eq!(
            titles(&kept),
            [
                "2-08 US Mexico Border.avi",
                "Anthony Bourdain/No Reservations/Season 2/Anthony Bourdain- No Reservations - S02E08 - Mexico & US Border.avi"
            ]
        );
    }

    #[test]
    fn keeps_everything_without_a_confirmation() {
        let records = vec![record("Show.S05E01.720p.mkv"), record("Show.S05E01.1080p.mkv")];
        assert_eq!(retain_requested_episode(records, 6, 1).len(), 2);
    }

    #[test]
    fn keeps_files_without_episode_numbers() {
        let records = vec![record("Show.S01E02.mkv"), record("Episode Name.mkv")];
        assert_eq!(titles(&retain_requested_episode(records, 1, 2)), ["Show.S01E02.mkv", "Episode Name.mkv"]);
    }
}

/// Guard protocol streams after cache retrieval; filenames take precedence over pack titles.
pub fn retain_requested_streams<T: std::borrow::Borrow<crate::domain::stream::Stream>>(
    streams: Vec<T>,
    id: &str,
) -> Vec<T> {
    let parts: Vec<_> = id.split(':').collect();
    if parts.len() != 3 || !parts[0].starts_with("tt") { return streams; }
    let (Ok(season), Ok(episode)) = (parts[1].parse::<i32>(), parts[2].parse::<i32>()) else { return streams; };
    let verdicts: Vec<_> = streams.iter().map(|stream| {
        let stream = stream.borrow();
        let filename = stream.behavior_hints.as_ref().and_then(|h| h.filename.as_deref()).filter(|s| !s.trim().is_empty());
        names_episode(filename.unwrap_or_else(|| stream.title.lines().next().unwrap_or("")), season, episode)
    }).collect();
    if !verdicts.contains(&Some(true)) { return streams; }
    streams.into_iter().zip(verdicts).filter(|(_, verdict)| *verdict != Some(false)).map(|(stream, _)| stream).collect()
}

/// The single release year a name carries (`Bad Santa 2 [2016].mkv` -> 2016). Names with no year, or with several
/// different ones (`Duology [2003-2016]`), give `None`; resolutions like 2160 are not years.
fn single_year(name: &str) -> Option<i32> {
    let bytes = name.as_bytes();
    let mut found = None;
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let digits = &bytes[i..i + 4];
        let bounded = (i == 0 || !bytes[i - 1].is_ascii_digit())
            && bytes.get(i + 4).is_none_or(|b| !b.is_ascii_digit());
        if bounded && digits.iter().all(u8::is_ascii_digit) && (digits.starts_with(b"19") || digits.starts_with(b"20")) {
            let year: i32 = std::str::from_utf8(digits).ok()?.parse().ok()?;
            if found.is_some_and(|y| y != year) {
                return None;
            }
            found = Some(year);
            i += 4;
        } else {
            i += 1;
        }
    }
    found
}

/// Drops movie streams whose file names another film's year, such as the sequel inside a duology pack mapped to the
/// first film. The requested year is the one most streams agree on; without a clear majority nothing is dropped,
/// and a year off by one is kept (festival vs. release year).
pub fn retain_requested_movie<T: std::borrow::Borrow<crate::domain::stream::Stream>>(streams: Vec<T>) -> Vec<T> {
    let years: Vec<Option<i32>> = streams
        .iter()
        .map(|stream| {
            let stream = stream.borrow();
            let filename = stream.behavior_hints.as_ref().and_then(|h| h.filename.as_deref()).filter(|s| !s.trim().is_empty());
            let name = filename.unwrap_or_else(|| stream.title.lines().next().unwrap_or(""));
            single_year(name.rsplit(['/', '\\']).next().unwrap_or(name))
        })
        .collect();
    let mut counts = std::collections::HashMap::new();
    for year in years.iter().flatten() {
        *counts.entry(*year).or_insert(0usize) += 1;
    }
    let known: usize = counts.values().sum();
    let Some((&requested, &votes)) = counts.iter().max_by_key(|(_, n)| **n) else { return streams };
    if votes < 3 || votes * 10 < known * 6 {
        return streams;
    }
    streams
        .into_iter()
        .zip(years)
        .filter(|(_, year)| year.is_none_or(|y| (y - requested).abs() <= 1))
        .map(|(stream, _)| stream)
        .collect()
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use crate::domain::stream::{Stream, BehaviorHints};
    fn stream(title: &str, filename: Option<&str>) -> Stream {
        Stream { title: title.into(), behavior_hints: filename.map(|f| BehaviorHints { filename: Some(f.into()), ..Default::default() }), ..Default::default() }
    }
    #[test]
    fn public_bourdain_response_drops_three_wrong_entries() {
        let streams = vec![
            stream("Season 7", Some("Anthony.Bourdain.No.Reservations.S07E17.720p.Holiday.Special.mkv")),
            stream("Season 4", Some("Anthony.Bourdain.No.Reservations.S04E17.720p.Spain.mkv")),
            stream("Collection", Some("2-08 US Mexico Border.avi")),
            stream("Anthony.Bourdain.No.Reservations.S07E17.Holiday.Special.HDTV.Xvi", None),
            stream("Collection", Some("Anthony Bourdain- No Reservations - S02E08 - Mexico & US Border.avi")),
        ];
        let result = retain_requested_streams(streams, "tt0475900:2:8");
        assert_eq!(result.len(), 2);
        assert!(result.iter().all(|s| s.title == "Collection"));
    }
    #[test]
    fn bad_santa_drops_the_sequel_file_of_the_duology_pack() {
        let mut streams = vec![
            stream("Bad Santa Duology [2003-2016] 1080p BluRay (UKBandit)\nBad Santa 2 [2016].mkv", Some("Bad Santa 2 [2016].mkv")),
            stream("Bad Santa Duology [2003-2016] 1080p BluRay (UKBandit)\nBad Santa [2003].mkv", Some("Bad Santa [2003].mkv")),
            stream("Bad Santa Duology 2003 2016 Extended", Some("Bad Santa 2003 Extended 1080p BONE.mkv")),
            stream("Bad.Santa.2003.UNRATED.2160p.HDR10", None),
            stream("Bad Santa Unrated (2004) 1080p", None),
            stream("Плохой Санта / Bad Santa [2003 BDRip 1080p]", None),
            stream("Bad.Santa.UNRATED.BluRay.1080p", None),
        ];
        streams = retain_requested_movie(streams);
        assert_eq!(streams.len(), 6);
        assert!(streams.iter().all(|s| !s.title.contains("Bad Santa 2 [2016]")));
    }
    #[test]
    fn movie_guard_needs_a_clear_majority() {
        let few = vec![stream("Film 2003", None), stream("Film 2016", None)];
        assert_eq!(retain_requested_movie(few).len(), 2);
        assert_eq!(single_year("Film.2160p.x265"), None);
        assert_eq!(single_year("Duology [2003-2016]"), None);
        assert_eq!(single_year("Bad Santa 2 [2016].mkv"), Some(2016));
    }
    #[test]
    fn preserves_unknown_files_and_unconfirmed_numbering() {
        assert_eq!(retain_requested_streams(vec![stream("Show.S07E17", Some("unknown.avi")), stream("Show.S02E08", None)], "tt1:2:8").len(), 2);
        assert_eq!(retain_requested_streams(vec![stream("Show.S07E17", None)], "tt1:2:8").len(), 1);
    }
}

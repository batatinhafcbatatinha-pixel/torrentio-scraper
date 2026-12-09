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

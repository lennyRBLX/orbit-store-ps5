use crate::{Result, io::sha256_hex};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    borrow::Cow,
    fs,
    io::{Cursor, Read},
    path::Path,
    time::Duration,
};
use zip::ZipArchive;

const MAX_DOWNLOAD: u64 = 32 * 1024 * 1024;
const MAX_CSV_BYTES: u64 = 96 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Provider {
    Metacritic,
    HowLongToBeat,
}

impl Provider {
    pub(crate) fn field(self) -> &'static str {
        match self {
            Self::Metacritic => "metacritic",
            Self::HowLongToBeat => "howLongToBeat",
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Row {
    pub title: String,
    #[serde(deserialize_with = "platform_classes")]
    pub platforms: Vec<&'static str>,
    pub year: Option<u16>,
    pub record: Option<Value>,
    pub identity: Option<u32>,
}

fn platform_classes<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<Vec<&'static str>, D::Error> {
    let names = Vec::<String>::deserialize(input)?;
    let mut platforms = Vec::with_capacity(names.len());
    platforms.extend(
        names
            .iter()
            .filter_map(|name| metacritic_platform(name).map(|name| platform_class(&name))),
    );
    Ok(platforms)
}

pub(crate) struct Snapshot {
    pub provider: Provider,
    pub url: String,
    pub checked_at: String,
    pub snapshot_at: Option<String>,
    pub license: Option<String>,
    pub rows: Vec<Row>,
}

impl Snapshot {
    pub(crate) fn dated_at(&self) -> &str {
        self.snapshot_at.as_deref().unwrap_or(&self.checked_at)
    }
}

struct Source {
    name: &'static str,
    pub url: &'static str,
    pub snapshot_at: &'static str,
    pub license: &'static str,
    pub provider: Provider,
    download: &'static str,
    sha256: &'static str,
    parse: fn(&[u8]) -> Result<Vec<Row>>,
}

const SOURCES: &[Source] = &[
    Source {
        name: "metacritic-2023.zip",
        url: "https://www.kaggle.com/datasets/sinaghafouri/video-games-on-metacriticcom/versions/2",
        snapshot_at: "2023-03-05",
        license: "CC0-1.0",
        provider: Provider::Metacritic,
        download: "https://www.kaggle.com/api/v1/datasets/download/sinaghafouri/video-games-on-metacriticcom?datasetVersionNumber=2",
        sha256: "905ea6fdee75c0ad49fbfacadefd4fb6bbc4434e0b5d7be97002bd6091eab351",
        parse: legacy_metacritic,
    },
    Source {
        name: "metacritic-2025.csv",
        url: "https://github.com/StadynR/metacritic-reviews-dataset/blob/ab86cd5be4bce45daf16d4207f064e7be5f8788f/metacritic_dataset_raw.csv",
        snapshot_at: "2025-10-07",
        license: "MIT",
        provider: Provider::Metacritic,
        download: "https://raw.githubusercontent.com/StadynR/metacritic-reviews-dataset/ab86cd5be4bce45daf16d4207f064e7be5f8788f/metacritic_dataset_raw.csv",
        sha256: "f37e367743f160e60912ef6039c5621ed178ac4f9c790d1a07f81d156a88aa97",
        parse: metacritic,
    },
    Source {
        name: "howlongtobeat-2025.zip",
        url: "https://www.kaggle.com/datasets/zaireali/howlongtobeat-games-scraper-2162025/versions/1",
        snapshot_at: "2025-02-17",
        license: "CC-BY-SA-4.0",
        provider: Provider::HowLongToBeat,
        download: "https://www.kaggle.com/api/v1/datasets/download/zaireali/howlongtobeat-games-scraper-2162025?datasetVersionNumber=1",
        sha256: "531945bd13397bbb79c3b84a796828abd74809eb6570302bd2c7d3e6cf121da0",
        parse: how_long_to_beat,
    },
];

fn verified(source: &Source, reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(MAX_DOWNLOAD + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_DOWNLOAD || sha256_hex(&bytes) != source.sha256 {
        return Err(format!("checksum or size mismatch for {}", source.name).into());
    }
    Ok(bytes)
}

pub(super) fn is_snapshot(path: &Path) -> bool {
    SOURCES.iter().any(|source| path.ends_with(source.name))
}

pub(super) fn prepare(cache: &Path, stage: &Path, offline: bool) -> Result<()> {
    let client = if offline {
        None
    } else {
        Some(
            Client::builder()
                .https_only(true)
                .timeout(Duration::from_secs(120))
                .redirect(reqwest::redirect::Policy::limited(4))
                .user_agent("OrbitCatalogueStage/1.0 (public metadata)")
                .build()?,
        )
    };
    for source in SOURCES {
        let cached = fs::File::open(cache.join(source.name))
            .map_err(Into::into)
            .and_then(|file| verified(source, file));
        let bytes = match (cached, &client) {
            (Ok(bytes), _) => Ok(bytes),
            (Err(error), None) => Err(error),
            (Err(_), Some(client)) => client
                .get(source.download)
                .send()
                .and_then(|response| response.error_for_status())
                .map_err(|error| error.without_url().into())
                .and_then(|response| verified(source, response)),
        };
        match bytes {
            Ok(bytes) => {
                fs::write(stage.join(source.name), bytes)?;
                eprintln!("Prepared {}", source.name);
            }
            Err(error) => eprintln!("Skipping {} enrichment: {error}", source.name),
        }
    }
    Ok(())
}

pub(crate) fn read(dir: &Path, sources: &mut Value) -> Result<Vec<Snapshot>> {
    let mut snapshots = Vec::new();
    for source in SOURCES {
        let file = match fs::File::open(dir.join(source.name)) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let bytes = verified(source, file)?;
        let rows = (source.parse)(&bytes).map_err(|error| format!("{}: {error}", source.name))?;
        sources[source.name] = json!({
            "file": format!("games/_sources/{}", source.name),
            "bytes": bytes.len(), "sha256": source.sha256, "url": source.url,
            "snapshotAt": source.snapshot_at, "license": source.license,
            "playStationRows": rows.iter().filter(|row| row.platforms.iter().any(|platform| matches!(*platform, "ps4" | "ps5"))).count(),
            "searchRows": rows.len()
        });
        snapshots.push(Snapshot {
            provider: source.provider,
            url: source.url.into(),
            checked_at: source.snapshot_at.into(),
            snapshot_at: Some(source.snapshot_at.into()),
            license: Some(source.license.into()),
            rows,
        });
    }
    Ok(snapshots)
}

pub(crate) fn year(date: &str) -> Option<u16> {
    date.get(..4)?
        .parse()
        .ok()
        .filter(|y| (1900..2100).contains(y))
}

pub(super) fn platform(name: &str) -> Option<&'static str> {
    match name.trim() {
        "PlayStation 4" | "ps4" => Some("ps4"),
        "PlayStation 5" | "ps5" => Some("ps5"),
        _ => None,
    }
}

fn known_metacritic_platform(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "playstation" | "ps1" => Some("playstation"),
        "playstation 2" | "playstation-2" | "ps2" => Some("ps2"),
        "playstation 3" | "playstation-3" | "ps3" => Some("ps3"),
        "playstation 4" | "playstation-4" | "ps4" => Some("ps4"),
        "playstation 5" | "playstation-5" | "ps5" => Some("ps5"),
        "psp" | "playstation portable" | "playstation-portable" => Some("psp"),
        "playstation vita" | "playstation-vita" | "vita" => Some("vita"),
        "pc" => Some("pc"),
        _ => None,
    }
}

pub(crate) fn metacritic_platform(name: &str) -> Option<Cow<'_, str>> {
    if let Some(platform) = known_metacritic_platform(name) {
        return Some(Cow::Borrowed(platform));
    }
    let name = name.trim();
    if name.is_empty() || name.len() > 80 {
        return None;
    }
    match name.to_ascii_lowercase().as_str() {
        "switch" => return Some(Cow::Borrowed("nintendo-switch")),
        "xb1" => return Some(Cow::Borrowed("xbox-one")),
        "xsx" => return Some(Cow::Borrowed("xbox-series-x")),
        _ => {}
    }
    let normalized = name
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase();
    (!normalized.is_empty()).then_some(Cow::Owned(normalized))
}

fn platform_class(platform: &str) -> &'static str {
    // Only these identifiers participate in PlayStation release matching.
    // The Metacritic record keeps the specific name of every scored platform.
    known_metacritic_platform(platform).unwrap_or("other")
}

pub(super) fn playtime_platform(name: &str) -> Option<&'static str> {
    match name.trim() {
        "PC" | "pc" => Some("pc"),
        "PlayStation" | "playstation" => Some("playstation"),
        "PlayStation 2" | "ps2" => Some("ps2"),
        other => platform(other),
    }
}

pub(super) fn critic_row(
    title: String,
    platform: &str,
    year: Option<u16>,
    score: Option<u32>,
    url: Option<String>,
) -> Row {
    let record = score
        .filter(|score| *score <= 100)
        .map(|score| json!({"score": score, "platform": platform, "url": url}));
    Row {
        title,
        platforms: vec![platform_class(platform)],
        year,
        record,
        identity: None,
    }
}

fn csv_score(score: &str) -> Option<u32> {
    let score = score.trim().parse::<f64>().ok()?;
    ((0.0..=100.0).contains(&score) && score.fract() == 0.0).then_some(score as u32)
}

pub(super) fn playtime_row(
    title: String,
    id: u32,
    platforms: Vec<&'static str>,
    year: Option<u16>,
    timings: [Option<u32>; 3],
) -> Option<Row> {
    if id == 0 || platforms.is_empty() {
        return None;
    }
    let mut values = Map::new();
    for (field, value) in ["mainMinutes", "extrasMinutes", "completionistMinutes"]
        .into_iter()
        .zip(timings)
    {
        if let Some(minutes) = value.filter(|value| (1..=600_000).contains(value)) {
            values.insert(field.into(), json!(minutes));
        }
    }
    let record = (!values.is_empty()).then(|| {
        values.insert("edition".into(), json!(title));
        values.insert(
            "url".into(),
            json!(format!("https://howlongtobeat.com/game/{id}")),
        );
        Value::Object(values)
    });
    Some(Row {
        title,
        platforms,
        year,
        record,
        identity: Some(id),
    })
}

#[derive(Deserialize)]
struct MetacriticRow {
    #[serde(alias = "title")]
    name: String,
    platform: String,
    release_date: String,
    metascore: String,
    #[serde(default)]
    url: Option<String>,
}

pub(super) fn metacritic(bytes: &[u8]) -> Result<Vec<Row>> {
    let mut rows = Vec::new();
    let mut csv = csv::Reader::from_reader(bytes);
    let headers = csv.headers()?;
    if !headers
        .iter()
        .any(|header| matches!(header, "name" | "title"))
        || ["platform", "release_date", "metascore"]
            .iter()
            .any(|name| !headers.iter().any(|header| header == *name))
    {
        return Err("unexpected Metacritic CSV schema".into());
    }
    for entry in csv.deserialize::<MetacriticRow>() {
        let entry = entry?;
        if let Some(platform) = metacritic_platform(&entry.platform) {
            // The export sometimes repeats the original release date on ports.
            let released = year(&entry.release_date).filter(|year| match platform.as_ref() {
                "ps4" => *year >= 2013,
                "ps5" => *year >= 2020,
                _ => true,
            });
            rows.push(critic_row(
                entry.name,
                &platform,
                released,
                csv_score(&entry.metascore),
                entry.url,
            ));
        }
    }
    Ok(rows)
}

#[derive(Deserialize)]
struct LegacyMetacriticRow {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Link")]
    url: String,
    #[serde(rename = "Release Date")]
    release_date: String,
    #[serde(rename = "Metascore")]
    metascore: String,
}

pub(super) fn legacy_metacritic(bytes: &[u8]) -> Result<Vec<Row>> {
    use chrono::Datelike;

    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    let mut rows = Vec::new();
    let files = archive
        .file_names()
        .filter_map(|name| {
            let platform = name.strip_prefix("01_")?.strip_suffix("_details.csv")?;
            Some((name.to_owned(), metacritic_platform(platform)?.into_owned()))
        })
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Err("Metacritic ZIP has no platform details CSVs".into());
    }
    for (name, platform) in files {
        let csv = archive.by_name(&name)?;
        if csv.size() > MAX_CSV_BYTES {
            return Err("Metacritic CSV exceeds 96 MiB".into());
        }
        for entry in csv::Reader::from_reader(csv).deserialize::<LegacyMetacriticRow>() {
            let entry = entry?;
            let year = chrono::NaiveDate::parse_from_str(entry.release_date.trim(), "%b %d, %Y")
                .ok()
                .and_then(|date| u16::try_from(date.year()).ok());
            rows.push(critic_row(
                entry.name.replace('-', " "),
                &platform,
                year,
                csv_score(&entry.metascore),
                Some(entry.url),
            ));
        }
    }
    Ok(rows)
}

#[derive(Deserialize)]
struct PlaytimeRow {
    game_game_id: u32,
    game_game_name: String,
    game_game_type: String,
    game_profile_platform: String,
    game_release_world: String,
    game_comp_main_count: u32,
    game_comp_main_avg: u32,
    game_comp_plus_count: u32,
    game_comp_plus_avg: u32,
    game_comp_100_count: u32,
    game_comp_100_avg: u32,
}

pub(super) fn minutes(count: u32, seconds: u32) -> Option<u32> {
    let minutes = (f64::from(seconds) / 60.0).round() as u32;
    (count > 0 && (1..=600_000).contains(&minutes)).then_some(minutes)
}

pub(super) fn how_long_to_beat(bytes: &[u8]) -> Result<Vec<Row>> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    let mut rows = Vec::new();
    let csv = archive.by_name("hltb_data.csv")?;
    if csv.size() > MAX_CSV_BYTES {
        return Err("HowLongToBeat CSV exceeds 96 MiB".into());
    }
    for entry in csv::Reader::from_reader(csv).deserialize::<PlaytimeRow>() {
        let entry = entry?;
        let is_game = matches!(
            entry.game_game_type.as_str(),
            "game" | "compil" | "sports" | "multi" | "endless"
        );
        let platforms: Vec<_> = entry
            .game_profile_platform
            .split(',')
            .filter_map(playtime_platform)
            .collect();
        if platforms.is_empty() {
            // Prerelease entries can supply a page ID before the provider
            // records any platforms or estimates. Only use these for lookup.
            if entry.game_profile_platform.trim().is_empty()
                && (is_game || entry.game_game_type.trim().is_empty())
                && entry.game_game_id > 0
                && !entry.game_game_name.trim().is_empty()
            {
                rows.push(Row {
                    title: entry.game_game_name,
                    platforms,
                    year: year(&entry.game_release_world),
                    record: None,
                    identity: Some(entry.game_game_id),
                });
            }
            continue;
        }
        let timings = if is_game {
            [
                minutes(entry.game_comp_main_count, entry.game_comp_main_avg),
                minutes(entry.game_comp_plus_count, entry.game_comp_plus_avg),
                minutes(entry.game_comp_100_count, entry.game_comp_100_avg),
            ]
        } else {
            [None; 3]
        };
        if let Some(row) = playtime_row(
            entry.game_game_name,
            entry.game_game_id,
            platforms,
            year(&entry.game_release_world),
            timings,
        ) {
            rows.push(row);
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_port_score_when_the_export_repeats_a_pre_console_date() {
        let snapshot =
            b"name,platform,release_date,metascore\nFixture,PlayStation 5,2019-10-15,94\n";
        let rows = metacritic(snapshot).unwrap();
        assert_eq!(rows[0].year, None);
        assert_eq!(rows[0].record.as_ref().unwrap()["score"], 94);
    }

    #[test]
    fn unclassified_playtime_rows_keep_only_the_page_identity() {
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        archive
            .start_file("hltb_data.csv", zip::write::SimpleFileOptions::default())
            .unwrap();
        use std::io::Write;
        archive.write_all(concat!(
            "game_game_id,game_game_name,game_game_type,game_profile_platform,game_release_world,",
            "game_comp_main_count,game_comp_main_avg,game_comp_plus_count,game_comp_plus_avg,",
            "game_comp_100_count,game_comp_100_avg\n",
            "162840,Is This Seat Taken?,,,,1,120,0,0,0,0\n",
            "42,Unrelated Xbox Game,game,Xbox Series X/S,2025-02-01,1,120,0,0,0,0\n",
        ).as_bytes()).unwrap();
        let rows = how_long_to_beat(archive.finish().unwrap().get_ref()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Is This Seat Taken?");
        assert_eq!(rows[0].identity, Some(162_840));
        assert!(rows[0].platforms.is_empty());
        assert!(rows[0].record.is_none());
    }
}

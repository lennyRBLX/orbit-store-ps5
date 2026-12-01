use super::insights::{
    self, Provider, Row, Snapshot, metacritic_platform, playtime_platform, year,
};
use crate::{
    Result,
    io::{read_json, sha256_hex},
};
use chrono::{NaiveDate, Utc};
use reqwest::{Url, blocking::Client, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_BYTES: u64 = 96 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Json,
    Csv,
    Zip,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Feed {
    provider: Provider,
    location: String,
    format: Format,
    data_source: Option<String>,
    license: Option<String>,
    snapshot_at: Option<String>,
    bearer_token_env: Option<String>,
}

pub struct InsightFeeds {
    config: PathBuf,
    feeds: Vec<Feed>,
}

impl InsightFeeds {
    pub fn load(config: &Path) -> Result<Self> {
        let config = config.canonicalize()?;
        let feeds = serde_json::from_value(read_json(&config)?)?;
        Ok(Self { config, feeds })
    }

    fn local_path(&self, feed: &Feed) -> PathBuf {
        self.config
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(&feed.location)
    }

    pub fn check_outside_stage(&self, stage: &Path) -> Result<()> {
        let local_feeds = self
            .feeds
            .iter()
            .filter(|feed| !feed.location.contains("://"));
        if self.config.starts_with(stage)
            || local_feeds.map(|feed| self.local_path(feed)).any(|file| {
                file.canonicalize()
                    .is_ok_and(|path| path.starts_with(stage))
            })
        {
            return Err("insight feed configuration and local exports must be outside the temporary staging directory".into());
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
struct CachedResponse {
    sha256: String,
    checked_at: String,
    etag: Option<String>,
    last_modified: Option<String>,
}

fn date(raw: &str) -> Result<String> {
    let parsed = NaiveDate::parse_from_str(raw, "%Y-%m-%d")?;
    if parsed.to_string() != raw {
        return Err("insight feed dates must use YYYY-MM-DD".into());
    }
    Ok(raw.into())
}

fn https(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| "invalid insight feed URL")?;
    if url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("insight feed URLs must use HTTPS without embedded credentials".into());
    }
    Ok(url)
}

fn bounded(reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_BYTES {
        return Err("empty insight feed or response exceeds 96 MiB".into());
    }
    Ok(bytes)
}

fn cached(path: &Path) -> Result<(CachedResponse, Vec<u8>)> {
    let mut file = BufReader::new(fs::File::open(path)?);
    let mut header = Vec::new();
    file.by_ref().take(8192).read_until(b'\n', &mut header)?;
    if !header.ends_with(b"\n") {
        return Err("missing insight feed cache header".into());
    }
    let metadata: CachedResponse = serde_json::from_slice(&header)?;
    date(&metadata.checked_at)?;
    let bytes = bounded(file)?;
    if metadata.sha256 != sha256_hex(&bytes) {
        return Err("insight feed cache checksum mismatch".into());
    }
    Ok((metadata, bytes))
}

fn request(
    client: &Client,
    feed: &Feed,
    url: &Url,
    previous: Option<&CachedResponse>,
) -> Result<Option<(CachedResponse, Vec<u8>)>> {
    let mut request = client.get(url.clone());
    if let Some(name) = &feed.bearer_token_env {
        let token = env::var(name)
            .map_err(|_| "insight feed bearer token environment variable is missing")?;
        if token.is_empty() {
            return Err("insight feed bearer token is empty".into());
        }
        request = request.bearer_auth(token);
    }
    if let Some(previous) = previous {
        if let Some(etag) = &previous.etag {
            request = request.header(header::IF_NONE_MATCH, etag);
        }
        if let Some(modified) = &previous.last_modified {
            request = request.header(header::IF_MODIFIED_SINCE, modified);
        }
    }
    let response = request.send().map_err(reqwest::Error::without_url)?;
    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!("insight feed HTTP {}", response.status()).into());
    }
    let get_header = |key| {
        response
            .headers()
            .get(key)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let etag = get_header(header::ETAG);
    let last_modified = get_header(header::LAST_MODIFIED);
    let bytes = bounded(response)
        .map_err(|_| "could not read a complete insight feed response within 96 MiB")?;
    Ok(Some((
        CachedResponse {
            sha256: sha256_hex(&bytes),
            checked_at: Utc::now().date_naive().to_string(),
            etag,
            last_modified,
        },
        bytes,
    )))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document<T> {
    snapshot_at: Option<String>,
    games: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Score {
    title: String,
    platform: String,
    release_year: Option<u16>,
    score: Option<u32>,
    url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Playtime {
    id: u32,
    #[serde(alias = "name")]
    title: String,
    platforms: Vec<String>,
    #[serde(alias = "release_year")]
    release_year: Option<u16>,
    main_minutes: Option<u32>,
    extras_minutes: Option<u32>,
    completionist_minutes: Option<u32>,
}

pub(super) fn playtime_search(bytes: &[u8]) -> Result<Vec<Row>> {
    #[derive(Deserialize)]
    struct SearchResults {
        #[serde(alias = "games")]
        items: Vec<Playtime>,
    }
    let results: SearchResults = serde_json::from_slice(bytes)?;
    Ok(results
        .items
        .into_iter()
        .filter_map(Playtime::row)
        .map(|mut row| {
            row.record = None;
            row
        })
        .collect())
}

pub(super) fn playtime_site_search(bytes: &[u8]) -> Result<Vec<Row>> {
    #[derive(Deserialize)]
    struct SearchResults {
        data: Vec<Game>,
    }

    #[derive(Deserialize)]
    struct Game {
        game_id: u32,
        game_name: String,
        profile_platform: Option<String>,
        release_world: Option<u16>,
    }

    let results: SearchResults = serde_json::from_slice(bytes)?;
    Ok(results
        .data
        .into_iter()
        .filter_map(|game| {
            let title = game.game_name.trim();
            if title.is_empty() {
                return None;
            }
            insights::playtime_row(
                title.into(),
                game.game_id,
                game.profile_platform
                    .as_deref()
                    .unwrap_or_default()
                    .split(',')
                    .filter_map(playtime_platform)
                    .collect(),
                game.release_world.filter(|&year| year > 0),
                [None; 3],
            )
        })
        .collect())
}

impl Playtime {
    fn row(self) -> Option<Row> {
        insights::playtime_row(
            self.title,
            self.id,
            self.platforms
                .iter()
                .filter_map(|name| playtime_platform(name))
                .collect(),
            self.release_year,
            [
                self.main_minutes,
                self.extras_minutes,
                self.completionist_minutes,
            ],
        )
    }
}

#[derive(Deserialize)]
struct PlaytimeCsv {
    id: u32,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    platform: String,
    release_date: String,
    main_story: Option<f64>,
    main_plus_sides: Option<f64>,
    completionist: Option<f64>,
    #[serde(default)]
    main_story_polled: Option<u32>,
    #[serde(default)]
    main_plus_sides_polled: Option<u32>,
    #[serde(default)]
    completionist_polled: Option<u32>,
}

fn playtime_csv(bytes: &[u8]) -> Result<Vec<Row>> {
    fn minutes(hours: Option<f64>, polled: Option<u32>) -> Option<u32> {
        if polled == Some(0) {
            return None;
        }
        let value = (hours? * 60.0).round();
        (1.0..=600_000.0).contains(&value).then_some(value as u32)
    }
    let mut rows = Vec::new();
    let mut csv = csv::Reader::from_reader(bytes);
    let headers = csv.headers()?;
    if [
        "id",
        "name",
        "type",
        "platform",
        "release_date",
        "main_story",
        "main_plus_sides",
        "completionist",
    ]
    .iter()
    .any(|name| !headers.iter().any(|header| header == *name))
    {
        return Err("unexpected HowLongToBeat CSV schema".into());
    }
    for entry in csv.deserialize::<PlaytimeCsv>() {
        let entry = entry?;
        if matches!(
            entry.kind.as_str(),
            "game" | "compil" | "sports" | "multi" | "endless"
        ) && let Some(row) = insights::playtime_row(
            entry.name,
            entry.id,
            entry
                .platform
                .split(',')
                .filter_map(playtime_platform)
                .collect(),
            year(&entry.release_date),
            [
                minutes(entry.main_story, entry.main_story_polled),
                minutes(entry.main_plus_sides, entry.main_plus_sides_polled),
                minutes(entry.completionist, entry.completionist_polled),
            ],
        ) {
            rows.push(row);
        }
    }
    Ok(rows)
}

fn parse(feed: &Feed, bytes: &[u8]) -> Result<(Option<String>, Vec<Row>)> {
    let (declared_date, mut rows) = match (feed.provider, feed.format) {
        (Provider::Metacritic, Format::Json) => {
            let data: Document<Score> = serde_json::from_slice(bytes)?;
            (
                data.snapshot_at,
                data.games
                    .into_iter()
                    .filter_map(|game| {
                        let platform = metacritic_platform(&game.platform)?;
                        Some(insights::critic_row(
                            game.title,
                            &platform,
                            game.release_year,
                            game.score,
                            game.url,
                        ))
                    })
                    .collect(),
            )
        }
        (Provider::HowLongToBeat, Format::Json) => {
            let data: Document<Playtime> = serde_json::from_slice(bytes)?;
            (
                data.snapshot_at,
                data.games.into_iter().filter_map(Playtime::row).collect(),
            )
        }
        (Provider::Metacritic, Format::Csv) => (None, insights::metacritic(bytes)?),
        (Provider::HowLongToBeat, Format::Csv) => (None, playtime_csv(bytes)?),
        (Provider::Metacritic, Format::Zip) => (None, insights::legacy_metacritic(bytes)?),
        (Provider::HowLongToBeat, Format::Zip) => (None, insights::how_long_to_beat(bytes)?),
    };
    rows.retain(|row| !row.title.trim().is_empty());
    for row in &mut rows {
        row.year = row.year.filter(|year| (1900..2100).contains(year));
    }
    let snapshot_at = declared_date
        .as_deref()
        .or(feed.snapshot_at.as_deref())
        .map(date)
        .transpose()?;
    Ok((snapshot_at, rows))
}

fn persist(path: &Path, metadata: &CachedResponse, body: &[u8]) -> Result<()> {
    fs::create_dir_all(
        path.parent()
            .ok_or("insight feed cache directory missing")?,
    )?;
    let temporary = path.with_extension("tmp");
    let mut file = fs::File::create(&temporary)?;
    serde_json::to_writer(&mut file, metadata)?;
    file.write_all(b"\n")?;
    file.write_all(body)?;
    drop(file);
    fs::rename(temporary, path)?;
    Ok(())
}

fn remote(
    feed: &Feed,
    url: &Url,
    cache: &Path,
    client: Option<&Client>,
) -> Result<(CachedResponse, &'static str, Option<String>, Vec<Row>)> {
    let cache_key = format!(
        "{}:{:?}:{}:{}",
        feed.provider.field(),
        feed.format,
        feed.bearer_token_env.as_deref().unwrap_or_default(),
        url
    );
    let path = cache.join(sha256_hex(cache_key.as_bytes()));
    let previous = cached(&path).ok();
    if let Some(client) = client {
        match request(
            client,
            feed,
            url,
            previous.as_ref().map(|(metadata, _)| metadata),
        ) {
            Ok(Some((metadata, body))) => match parse(feed, &body) {
                Ok((snapshot_at, rows)) => {
                    persist(&path, &metadata, &body)?;
                    return Ok((metadata, "downloaded", snapshot_at, rows));
                }
                Err(error) => eprintln!(
                    "{} feed response was invalid: {error}",
                    feed.provider.field()
                ),
            },
            Ok(None) => {
                let (mut metadata, body) =
                    previous.ok_or("unexpected 304 without a cached feed")?;
                let (snapshot_at, rows) = parse(feed, &body)?;
                metadata.checked_at = Utc::now().date_naive().to_string();
                persist(&path, &metadata, &body)?;
                return Ok((metadata, "unchanged", snapshot_at, rows));
            }
            Err(error) => eprintln!("{} feed refresh failed: {error}", feed.provider.field()),
        }
    }
    let (metadata, body) = previous.ok_or("no verified feed cache available")?;
    let (snapshot_at, rows) = parse(feed, &body)?;
    Ok((metadata, "cached", snapshot_at, rows))
}

pub(crate) fn read(
    root: &Path,
    inputs: &InsightFeeds,
    offline: bool,
    sources: &mut Value,
) -> Result<Vec<Snapshot>> {
    let cache = root.join("data/.cache/insight-feeds");
    let client = (!offline)
        .then(|| {
            Client::builder()
                .https_only(true)
                .timeout(Duration::from_secs(120))
                .redirect(reqwest::redirect::Policy::limited(4))
                .user_agent("OrbitCatalogueStage/1.0 (metadata feeds)")
                .build()
        })
        .transpose()?;
    let mut snapshots = Vec::new();
    for (index, feed) in inputs.feeds.iter().enumerate() {
        let remote_url = feed
            .location
            .contains("://")
            .then(|| https(&feed.location))
            .transpose()?;
        let mut attribution = match (&feed.data_source, &remote_url) {
            (Some(source), _) => https(source)?,
            (None, Some(url)) if feed.bearer_token_env.is_none() => url.clone(),
            _ => {
                return Err(
                    "local or authenticated insight feeds need a public dataSource URL".into(),
                );
            }
        };
        attribution.set_query(None);
        attribution.set_fragment(None);
        let (metadata, status, snapshot_at, rows) = if let Some(url) = &remote_url {
            match remote(feed, url, &cache, client.as_ref()) {
                Ok(result) => result,
                Err(error) => {
                    eprintln!(
                        "Skipping {} feed {}: {error}",
                        feed.provider.field(),
                        index + 1
                    );
                    continue;
                }
            }
        } else {
            let file = inputs.local_path(feed);
            let body = bounded(fs::File::open(&file)?)?;
            let (snapshot_at, rows) =
                parse(feed, &body).map_err(|error| format!("{}: {error}", file.display()))?;
            (
                CachedResponse {
                    sha256: sha256_hex(&body),
                    checked_at: Utc::now().date_naive().to_string(),
                    etag: None,
                    last_modified: None,
                },
                "file",
                snapshot_at,
                rows,
            )
        };
        let key = format!("{}-feed-{}", feed.provider.field(), index + 1);
        sources[key] = json!({"url":attribution.as_str(),"sha256":metadata.sha256,"status":status,
            "checkedAt":metadata.checked_at,"snapshotAt":snapshot_at,"license":feed.license,"playStationRows":rows.len()});
        eprintln!(
            "{} feed {}: {status}, {} PlayStation rows",
            feed.provider.field(),
            index + 1,
            rows.len()
        );
        snapshots.push(Snapshot {
            provider: feed.provider,
            url: attribution.into(),
            checked_at: metadata.checked_at,
            snapshot_at,
            license: feed.license.clone(),
            rows,
        });
    }
    Ok(snapshots)
}

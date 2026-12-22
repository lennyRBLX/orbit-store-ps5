use super::{
    game_metadata::{apply_store_metadata, title_ids},
    playstation_game_pages,
    playstation_store::{self, Metadata, Pages, image_host},
};
use crate::{
    PackageOptions, Result as AppResult,
    categorize::{full_title_key, normalized_title},
    collect::staged::{string, strings},
    now_unix,
};
use image::{GenericImageView, ImageFormat, ImageReader, Limits};
use reqwest::{StatusCode, Url, blocking::Client};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Cursor, Read},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

const STORE_LOOKUP_VERSION: u8 = 4;
const COVER_ORDER_VERSION: u8 = 1;
const GRID_LOGO_ORDER_VERSION: u8 = 1;

/// A single pool per run. Apply timeout and user agent per request so that
/// reusing a connection never changes the caller's request policy.
#[derive(Default)]
pub(super) struct ArtworkPool {
    client: Option<Client>,
    distances: Arc<Distances>,
}

#[derive(Default)]
struct Distances(Mutex<BTreeMap<Url, Arc<OnceLock<Option<u32>>>>>);

pub(super) enum Phase {
    GamePages,
    Titles,
    Covers,
}

pub(super) struct ArtworkClient {
    distances: Arc<Distances>,
    client: Client,
    timeout: Duration,
    agent: &'static str,
}

impl ArtworkPool {
    pub(super) fn client(&mut self, phase: Phase) -> reqwest::Result<ArtworkClient> {
        let client = match &self.client {
            Some(client) => client,
            None => self.client.insert(
                Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()?,
            ),
        };
        const ARTWORK: &str = "OrbitCatalogueStage/1.0 (public artwork)";
        let (seconds, agent) = match phase {
            Phase::GamePages => (15, ARTWORK),
            Phase::Titles => (10, ARTWORK),
            Phase::Covers => (8, "OrbitCatalogueStage/1.0 (public cover art)"),
        };
        Ok(ArtworkClient {
            distances: Arc::clone(&self.distances),
            client: client.clone(),
            timeout: Duration::from_secs(seconds),
            agent,
        })
    }
}

impl ArtworkClient {
    /// Coalesce only unresized anonymous image checks. Keep all query
    /// parameters, since different sizes may refer to different images.
    pub(super) fn measure_cover(
        &self,
        mut url: Url,
        measure: impl FnOnce() -> Option<u32>,
    ) -> Option<u32> {
        url.set_fragment(None);
        let entry = self
            .distances
            .0
            .lock()
            .expect("image distances")
            .entry(url.clone())
            .or_default()
            .clone();
        // Perform network I/O outside the map lock. Failed measurements are
        // visible to current waiters, then removed to allow a later retry.
        let distance = *entry.get_or_init(measure);
        if distance.is_none() {
            let mut measurements = self.distances.0.lock().expect("image distances");
            if measurements
                .get(&url)
                .is_some_and(|current| Arc::ptr_eq(current, &entry))
            {
                measurements.remove(&url);
            }
        }
        distance
    }

    pub(super) fn get(&self, url: impl reqwest::IntoUrl) -> reqwest::blocking::RequestBuilder {
        self.client
            .get(url)
            .timeout(self.timeout)
            .header(reqwest::header::USER_AGENT, self.agent)
    }
}

#[derive(Default)]
struct Lookup {
    pub title: String,
    pub title_ids: BTreeSet<String>,
    pub store_aliases: BTreeSet<String>,
    pub steam_ids: BTreeSet<u64>,
    pub covers: BTreeSet<String>,
    pub platforms: BTreeSet<String>,
}

impl Lookup {
    fn can_check_store(&self, pages: &BTreeMap<String, Pages>) -> bool {
        let name = playstation_store::title_key(&self.title);
        pages.get(&name).is_some_and(Pages::has_store_id)
            || self
                .title_ids
                .iter()
                .any(|id| playstation_store::patch_host(id).is_some())
            || playstation_store::shorter_title_products(
                pages,
                &name,
                &self.title_ids,
                &self.platforms,
            )
            .next()
            .is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Provider {
    PlayStation,
    Steam,
    SteamGridDb,
}

#[derive(Serialize, Deserialize)]
struct Cached {
    checked_at: u64,
    checked_grid: bool,
    #[serde(default)]
    grid_logo_order_version: u8,
    #[serde(default)]
    checked_playstation: bool,
    logo: Option<(Provider, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    store: Option<Metadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    store_checked_at: Option<u64>,
    #[serde(default)]
    store_lookup_version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    covers: Option<[String; 2]>,
    #[serde(default)]
    cover_order_version: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    prefer_fallback: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    cover_distances: BTreeMap<String, u32>,
}

impl Cached {
    fn fresh(&self, now: u64, has_grid: bool, has_playstation: bool) -> bool {
        if has_playstation && !self.checked_playstation {
            return false;
        }
        let days = match self.logo.as_ref().map(|(provider, _)| provider) {
            Some(Provider::PlayStation) => 30,
            Some(Provider::SteamGridDb)
                if has_grid && self.grid_logo_order_version != GRID_LOGO_ORDER_VERSION =>
            {
                return false;
            }
            Some(Provider::Steam | Provider::SteamGridDb) => 7,
            None if has_grid && !self.checked_grid => return false,
            None => 1,
        };
        now.saturating_sub(self.checked_at) < days * 86400
    }

    fn store_fresh(&self, now: u64) -> bool {
        if self.store.is_none() && self.store_lookup_version != STORE_LOOKUP_VERSION {
            return false;
        }
        let days = if self.store.is_some() { 7 } else { 1 };
        self.store_checked_at
            .is_some_and(|checked| now.saturating_sub(checked) < days * 86400)
    }

    fn store_needs_refresh(&self, now: u64) -> bool {
        !self.store_fresh(now)
            || self
                .store
                .as_ref()
                .is_some_and(Metadata::needs_theme_sample)
    }

    fn cover_preference(&self, primary: &str, fallback: &str) -> Option<bool> {
        let [cached_primary, cached_fallback] = self.covers.as_ref()?;
        if cached_primary != primary || cached_fallback != fallback {
            return None;
        }
        // Old comparisons treated an unavailable primary as worse than any fallback.
        if self.prefer_fallback
            && self.cover_order_version != COVER_ORDER_VERSION
            && !playstation_store::is_package_icon(fallback)
        {
            return None;
        }
        Some(self.prefer_fallback)
    }

    fn covers_sized(&self, covers: &BTreeSet<String>) -> bool {
        let candidates = covers.iter().chain(
            self.store
                .iter()
                .filter_map(|store| store.icon.as_ref())
                .filter(|url| !covers.contains(*url)),
        );
        candidates.clone().take(2).count() < 2
            || candidates
                .into_iter()
                .all(|url| self.cover_distances.contains_key(url))
    }

    fn order_covers(&self, game: &mut crate::schema::Game) {
        let alternate = game.icon_alternate_url.take().unwrap_or_default();
        let mut covers = [
            std::mem::take(&mut game.icon_url),
            std::mem::take(&mut game.icon_fallback_url),
            alternate,
        ];
        // A measured square is conclusive. Otherwise keep an unmeasured
        // primary, and keep the existing source order for ties.
        if self
            .cover_distances
            .get(&covers[0])
            .is_some_and(|&distance| distance < u32::MAX)
            || covers[1..]
                .iter()
                .any(|url| self.cover_distances.get(url) == Some(&0))
        {
            covers.sort_by_key(|url| self.cover_distances.get(url).copied().unwrap_or(u32::MAX));
        }
        let [primary, fallback, alternate] = covers;
        game.icon_url = primary;
        game.icon_fallback_url = fallback;
        game.icon_alternate_url = (!alternate.is_empty()).then_some(alternate);
    }
}

pub(super) fn steam_app(url: &str) -> Option<u64> {
    let url = Url::parse(url).ok()?;
    if url.scheme() != "https" || !url.host_str()?.ends_with(".steamstatic.com") {
        return None;
    }
    let mut path = url.path_segments()?;
    path.find(|segment| *segment == "apps")?;
    path.next()?.parse().ok()
}

fn image_has_alpha(client: &ArtworkClient, url: &str) -> bool {
    const MAX_BYTES: u64 = 12 * 1024 * 1024;
    let Ok(response) = client.get(url).send() else {
        return false;
    };
    if response.status() != StatusCode::OK
        || response
            .content_length()
            .is_some_and(|size| size > MAX_BYTES)
    {
        return false;
    }
    let mut bytes = Vec::new();
    if response
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_BYTES
    {
        return false;
    }
    let Ok(mut reader) = ImageReader::new(Cursor::new(bytes)).with_guessed_format() else {
        return false;
    };
    if !matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::WebP)) {
        return false;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().is_ok_and(|image| {
        image.color().has_alpha()
            && image.pixels().any(|(_, _, pixel)| pixel.0[3] == 0)
            && image.pixels().any(|(_, _, pixel)| pixel.0[3] > 0)
    })
}

fn steam_logo(client: &ArtworkClient, game: &Lookup, name: &str) -> Option<String> {
    let art = |id| {
        let url = format!(
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{id}/logo.png"
        );
        image_has_alpha(client, &url).then_some(url)
    };
    if let Some(logo) = game.steam_ids.iter().copied().find_map(art) {
        return Some(logo);
    }
    let mut seen = game.steam_ids.clone();
    let data = client
        .get("https://store.steampowered.com/api/storesearch/")
        .query(&[
            ("term", game.title.as_str()),
            ("l", "english"),
            ("cc", "US"),
        ])
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json::<Value>()
        .ok()?;
    data["items"]
        .as_array()?
        .iter()
        .filter(|item| {
            item["type"] == "app"
                && item["name"]
                    .as_str()
                    .is_some_and(|title| normalized_title(title) == name)
        })
        .filter_map(|item| item["id"].as_u64())
        .filter(|id| seen.insert(*id))
        .find_map(art)
}

fn steam_grid_logo(client: &ArtworkClient, key: &str, game: &Lookup, name: &str) -> Option<String> {
    let mut search = Url::parse("https://www.steamgriddb.com/api/v2/search/autocomplete/").ok()?;
    search
        .path_segments_mut()
        .ok()?
        .pop_if_empty()
        .push(&game.title);
    let data = client
        .get(search)
        .bearer_auth(key)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json::<Value>()
        .ok()?;
    let id = data["data"].as_array()?.iter().find(|item| {
        item["name"]
            .as_str()
            .is_some_and(|title| normalized_title(title) == name)
    })?["id"]
        .as_u64()?;
    let data = client
        .get(format!(
            "https://www.steamgriddb.com/api/v2/logos/game/{id}"
        ))
        .bearer_auth(key)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json::<Value>()
        .ok()?;
    let mut logos = data["data"].as_array()?.iter().collect::<Vec<_>>();
    logos.sort_by_key(|logo| {
        logo["width"]
            .as_u64()
            .zip(logo["height"].as_u64())
            .and_then(|(width, height)| {
                Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?))
            })
            .filter(|&(width, height)| width > 0 && height > 0)
            .map_or(u32::MAX, |(width, height)| {
                playstation_store::square_distance(width, height)
            })
    });
    logos
        .iter()
        .filter_map(|logo| logo["url"].as_str())
        .find(|url| {
            image_host(url, &["cdn.steamgriddb.com", "cdn2.steamgriddb.com"])
                && image_has_alpha(client, url)
        })
        .map(str::to_owned)
}

fn write_cache(path: &Path, cache: &BTreeMap<String, Cached>) -> AppResult<()> {
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, serde_json::to_vec(cache)?)?;
    fs::rename(temp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Game;
    use serde_json::json;

    #[test]
    fn ranks_all_measured_covers_and_keeps_source_order_for_ties() {
        let cache: Cached = serde_json::from_value(json!({
            "checked_at": 0,
            "checked_grid": false,
            "cover_distances": { "wide": 4500, "nearly-square": 20, "square": 0 }
        }))
        .unwrap();
        let mut game = Game {
            icon_url: "wide".into(),
            icon_fallback_url: "nearly-square".into(),
            icon_alternate_url: Some("square".into()),
            ..Game::default()
        };
        cache.order_covers(&mut game);
        assert_eq!(game.icon_url, "square");
        assert_eq!(game.icon_fallback_url, "nearly-square");
        assert_eq!(game.icon_alternate_url.as_deref(), Some("wide"));
        cache.order_covers(&mut game);
        assert_eq!(game.icon_url, "square");

        let mut game = Game {
            icon_url: "unmeasured".into(),
            icon_fallback_url: "nearly-square".into(),
            ..Game::default()
        };
        cache.order_covers(&mut game);
        assert_eq!(game.icon_url, "unmeasured");
    }
}

fn collect(
    pool: &mut ArtworkPool,
    root: &Path,
    lookups: &BTreeMap<String, Lookup>,
    online: bool,
    workers: usize,
    now: u64,
    pages: &BTreeMap<String, playstation_store::Pages>,
) -> AppResult<BTreeMap<String, Cached>> {
    let cache_file = root.join("data/.cache/text-logos.json");
    let mut cache: BTreeMap<String, Cached> = match fs::read(&cache_file) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error.into()),
    };
    if online {
        let grid = std::env::var("STEAMGRIDDB_API_KEY")
            .ok()
            .filter(|key| !key.is_empty());
        if grid.is_none() {
            eprintln!("SteamGridDB logo lookups require STEAMGRIDDB_API_KEY");
        }
        let jobs: Vec<_> = lookups
            .iter()
            .filter(|(name, lookup)| {
                let has_store = lookup.can_check_store(pages);
                !cache.get(*name).is_some_and(|row| {
                    row.fresh(now, grid.is_some(), has_store)
                        && (!has_store || !row.store_needs_refresh(now))
                        && row.covers_sized(&lookup.covers)
                })
            })
            .collect();
        if !jobs.is_empty() {
            eprintln!(
                "Look up artwork and PlayStation Store metadata for {} catalogue titles",
                jobs.len()
            );
            let client = pool.client(Phase::Titles)?;
            let next = AtomicUsize::new(0);
            let results: Vec<_> = jobs.iter().map(|_| OnceLock::new()).collect();
            std::thread::scope(|scope| {
                for _ in 0..workers.clamp(1, 12).min(jobs.len()) {
                    scope.spawn(|| {
                        while let Some((index, &(name, game))) = {
                            let index = next.fetch_add(1, Ordering::Relaxed);
                            jobs.get(index).map(|job| (index, job))
                        } {
                            let previous = cache.get(name);
                            let store_result = (game.can_check_store(pages)
                                && previous.is_none_or(|row| row.store_needs_refresh(now)))
                            .then(|| {
                                let current = previous.filter(|row| row.store_fresh(now));
                                let mut store = match current {
                                    Some(row) => row.store.clone(),
                                    None => playstation_store::fetch_for_game(
                                        &client,
                                        pages,
                                        &game.title_ids,
                                        &game.platforms,
                                        &game.title,
                                        &game.store_aliases,
                                    )?,
                                };
                                if let Some(metadata) = &mut store {
                                    if metadata.key_art.is_none() {
                                        metadata.key_art = previous
                                            .and_then(|row| row.store.as_ref())
                                            .and_then(|old| old.key_art.clone());
                                    }
                                    metadata.sample_theme(&client);
                                }
                                Ok::<_, reqwest::Error>((
                                    store,
                                    current.map_or(Some(now), |row| row.store_checked_at),
                                ))
                            });
                            let store = match store_result {
                                Some(Ok((ref store, _))) => store.as_ref(),
                                _ => previous.and_then(|row| row.store.as_ref()),
                            };
                            let old_logo = previous.and_then(|row| row.logo.as_ref());
                            let logo = store
                                .and_then(|store| store.logo.as_ref())
                                .filter(|url| {
                                    old_logo.is_some_and(|(provider, old)| {
                                        matches!(provider, Provider::PlayStation) && old == *url
                                    }) || image_has_alpha(&client, url)
                                })
                                .map(|url| (Provider::PlayStation, url.clone()))
                                .or_else(|| {
                                    if let Some(row) =
                                        previous.filter(|row| row.fresh(now, grid.is_some(), false))
                                    {
                                        return row.logo.clone();
                                    }
                                    steam_logo(&client, game, name)
                                        .map(|url| (Provider::Steam, url))
                                        .or_else(|| {
                                            grid.as_deref()
                                                .and_then(|key| {
                                                    steam_grid_logo(&client, key, game, name)
                                                })
                                                .map(|url| (Provider::SteamGridDb, url))
                                        })
                                });
                            let mut cover_urls = game.covers.clone();
                            cover_urls.extend(store.and_then(|store| store.icon.clone()));
                            let cover_distances = (cover_urls.len() > 1)
                                .then_some(cover_urls)
                                .into_iter()
                                .flatten()
                                .map(|url| {
                                    let distance = previous
                                        .and_then(|row| row.cover_distances.get(&url).copied())
                                        .filter(|&distance| distance != u32::MAX)
                                        .unwrap_or_else(|| {
                                            playstation_store::cover_distance(&client, &url)
                                        });
                                    (url, distance)
                                })
                                .collect();
                            results[index]
                                .set((store_result, logo, cover_distances))
                                .expect("one worker per title");
                            if (index + 1) % 500 == 0 {
                                eprintln!("Artwork lookups started: {}/{}", index + 1, jobs.len());
                            }
                        }
                    });
                }
            });
            for ((name, _), result) in jobs.into_iter().zip(results) {
                let (store_result, logo, cover_distances) =
                    result.into_inner().expect("lookup finished");
                let previous = cache.remove(name);
                let checked_at = previous
                    .as_ref()
                    .filter(|row| row.logo == logo && row.fresh(now, grid.is_some(), false))
                    .map_or(now, |row| row.checked_at);
                let (store, store_checked_at, store_lookup_version) = match store_result {
                    Some(Ok((store, checked_at))) => (store, checked_at, STORE_LOOKUP_VERSION),
                    _ => previous
                        .as_ref()
                        .map(|row| {
                            (
                                row.store.clone(),
                                row.store_checked_at,
                                row.store_lookup_version,
                            )
                        })
                        .unwrap_or_default(),
                };
                cache.insert(
                    name.to_owned(),
                    Cached {
                        checked_at,
                        checked_grid: grid.is_some(),
                        grid_logo_order_version: if grid.is_some() {
                            GRID_LOGO_ORDER_VERSION
                        } else {
                            previous
                                .as_ref()
                                .map_or(0, |row| row.grid_logo_order_version)
                        },
                        checked_playstation: true,
                        logo,
                        store,
                        store_checked_at,
                        store_lookup_version,
                        covers: previous.as_ref().and_then(|row| row.covers.clone()),
                        cover_order_version: previous
                            .as_ref()
                            .map_or(0, |row| row.cover_order_version),
                        prefer_fallback: previous.as_ref().is_some_and(|row| row.prefer_fallback),
                        cover_distances,
                    },
                );
            }
            write_cache(&cache_file, &cache)?;
        }
    }
    Ok(cache)
}

struct ArchivedCover {
    icon_url: String,
    icon_fallback_url: String,
    icon_alternate_url: Option<String>,
}

#[derive(Default)]
pub(crate) struct ArchivedCovers(BTreeMap<String, ArchivedCover>);

impl ArchivedCovers {
    pub(crate) fn snapshot(games: &[crate::schema::Game]) -> Self {
        Self(
            games
                .iter()
                .filter(|game| !game.icon_url.is_empty())
                .map(|game| {
                    (
                        game.orbit_id.clone(),
                        ArchivedCover {
                            icon_url: game.icon_url.clone(),
                            icon_fallback_url: game.icon_fallback_url.clone(),
                            icon_alternate_url: game.icon_alternate_url.clone(),
                        },
                    )
                })
                .collect(),
        )
    }
}

pub(crate) fn apply(
    games: &mut [crate::schema::Game],
    sources: &[Value],
    canonical: &[usize],
    padrino: &Value,
    archived_covers: &ArchivedCovers,
    options: &PackageOptions,
    new_games_only: bool,
) -> AppResult<()> {
    let root = &options.root;
    let pages = playstation_store::atlas_index(root)?;
    let mut lookups = BTreeMap::<String, Lookup>::new();
    let mut names_by_id = BTreeMap::new();
    let mut alias_platforms = BTreeMap::<String, BTreeSet<&str>>::new();
    let new_ids: BTreeSet<_> = games.iter().map(|game| game.orbit_id.as_str()).collect();
    for (index, source) in sources.iter().enumerate() {
        let canonical_game = &sources[canonical[index]];
        if new_games_only && !new_ids.contains(string(canonical_game, "id")) {
            continue;
        }
        let title = string(canonical_game, "title");
        let name = normalized_title(title);
        if name.is_empty() {
            continue;
        }
        if index == canonical[index] {
            names_by_id.insert(string(source, "id"), name.clone());
        }
        let lookup = lookups.entry(name).or_default();
        lookup.title = title.to_owned();
        lookup.store_aliases.extend(
            std::iter::once(string(source, "title"))
                .map(str::to_owned)
                .chain(strings(source.get("aliases")))
                .map(|alias| playstation_store::title_key(&alias))
                .filter(|alias| !alias.is_empty()),
        );
        if let Some(platform) = source["platforms"][0].as_str() {
            lookup.platforms.insert(platform.to_owned());
            if index != canonical[index] {
                alias_platforms
                    .entry(normalized_title(string(source, "title")))
                    .or_default()
                    .insert(platform);
            }
        }
        lookup.title_ids.extend(title_ids(source));
        for field in ["cover", "coverFallback", "hero", "heroFallback"] {
            if let Some(id) = source["metadata"][field].as_str().and_then(steam_app) {
                lookup.steam_ids.insert(id);
            }
        }
    }
    for game in padrino["games"].as_array().into_iter().flatten() {
        let name = normalized_title(string(game, "title"));
        if let Some(lookup) = lookups.get_mut(&name)
            && let Some(id) = game
                .pointer("/art/logo")
                .and_then(Value::as_str)
                .and_then(steam_app)
        {
            lookup.steam_ids.insert(id);
        }
    }
    for game in games.iter() {
        if let Some(lookup) = names_by_id
            .get(game.orbit_id.as_str())
            .and_then(|name| lookups.get_mut(name))
        {
            lookup.covers.extend(
                [&game.icon_url, &game.icon_fallback_url]
                    .into_iter()
                    .filter(|url| !url.is_empty())
                    .cloned(),
            );
        }
    }
    let mut key_art_names = BTreeMap::<_, BTreeSet<_>>::new();
    for lookup in lookups.values() {
        key_art_names
            .entry(playstation_store::title_key(&lookup.title))
            .or_default()
            .extend(lookup.title_ids.iter().cloned());
    }
    let mut pool = ArtworkPool::default();
    let key_art = playstation_game_pages::collect(
        &mut pool,
        root,
        &key_art_names,
        options.refresh_key_art || options.fetch_artwork,
        options.workers,
    )?;
    let cache = collect(
        &mut pool,
        root,
        &lookups,
        options.fetch_artwork,
        options.workers,
        now_unix(),
        &pages,
    )?;
    for game in games.iter_mut() {
        let display_name = normalized_title(&game.title);
        let name = names_by_id
            .get(game.orbit_id.as_str())
            .unwrap_or(&display_name);
        let row = cache.get(name);
        let store_name = playstation_store::title_key(
            lookups
                .get(name)
                .map_or(&game.title, |lookup| &lookup.title),
        );
        let developer = pages
            .get(&store_name)
            .and_then(|pages| pages.developer.as_deref());
        let verified =
            playstation_store::verified_artwork(&store_name, &game.playstation_title_ids);
        let reviewed_cover = match game.orbit_id.as_str() {
            "007-the-world-is-not-enough" => Some(
                "https://raw.githubusercontent.com/libretro-thumbnails/Sony_-_PlayStation/master/Named_Boxarts/007%20-%20The%20World%20Is%20Not%20Enough%20%28USA%29.png",
            ),
            "hitman-absolution-hd"
                if game
                    .playstation_title_ids
                    .iter()
                    .any(|id| id == "CUSA12650") =>
            {
                Some(
                    "https://raw.githubusercontent.com/B4ckd0orl/Padrino-Store/main/covers/CUSA12650.jpg",
                )
            }
            _ => None,
        };
        let cached_logo = row.and_then(|item| item.logo.as_ref());
        game.text_logo = cached_logo
            .filter(|(provider, _)| *provider == Provider::PlayStation)
            .map(|(_, url)| url.clone())
            .or_else(|| verified.map(|art| art.logo.to_owned()))
            .or_else(|| cached_logo.map(|(_, url)| url.clone()));
        let prefer_fallback = row
            .and_then(|row| row.cover_preference(&game.icon_url, &game.icon_fallback_url))
            .unwrap_or(false);
        // The title-level Store cache can use either edition's release date.
        let use_store_date = lookups.get(name).is_none_or(|lookup| {
            lookup.platforms.len() < 2
                && alias_platforms.get(name).is_none_or(|platforms| {
                    platforms
                        .iter()
                        .all(|&platform| lookup.platforms.contains(platform))
                })
        });
        let store = row.and_then(|item| item.store.as_ref());
        if game.playstation_title_ids.is_empty()
            && let Some(store) = store
            && store
                .title
                .as_deref()
                .is_some_and(|title| full_title_key(title) == full_title_key(&game.title))
            && let Some(product) = store.product_id.as_deref()
            && let Some(platform) = playstation_store::product_platform(product)
            && lookups
                .get(name)
                .is_some_and(|lookup| lookup.platforms.contains(platform))
            && let Some(id) = playstation_store::product_title_id(product)
        {
            game.playstation_title_ids.push(id.to_owned());
        }
        apply_store_metadata(
            game,
            store,
            reviewed_cover.or_else(|| verified.map(|art| art.cover)),
            key_art
                .get(&store_name)
                .and_then(|art| art.matching_url(&game.playstation_title_ids))
                .or_else(|| {
                    key_art
                        .get(name)
                        .and_then(|art| art.matching_url(&game.playstation_title_ids))
                }),
            developer,
            use_store_date,
            prefer_fallback,
        );
        if verified.is_none()
            && reviewed_cover.is_none()
            && let Some(row) = row
        {
            row.order_covers(game);
        }
    }
    // Reuse published art when its source disappeared, or when the same
    // candidate was previously published as a fallback to the retained cover.
    for game in games.iter_mut() {
        let Some(previous) = archived_covers.0.get(game.orbit_id.as_str()) else {
            continue;
        };
        if game.icon_url.is_empty()
            || (!options.refresh_covers
                && !options.fetch_artwork
                && [&previous.icon_fallback_url]
                    .into_iter()
                    .chain(previous.icon_alternate_url.iter())
                    .any(|url| {
                        playstation_store::asset_key(url)
                            == playstation_store::asset_key(&game.icon_url)
                    }))
        {
            game.icon_url.clone_from(&previous.icon_url);
            game.icon_fallback_url
                .clone_from(&previous.icon_fallback_url);
            game.icon_alternate_url
                .clone_from(&previous.icon_alternate_url);
        }
    }
    super::covers::apply(
        &mut pool, games, sources, canonical, padrino, &pages, options,
    )?;
    super::reviewed_artwork::apply(games)
}

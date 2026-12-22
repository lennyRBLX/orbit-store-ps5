use super::artwork::{ArtworkClient, ArtworkPool, Phase};
use super::playstation_store::{self as store, Pages, asset_key};
use crate::{
    PackageOptions, Result,
    categorize::{full_title_key, normalized_title, without_platform_label},
    collect::{insights::year, staged::string},
    io::read_gzip,
    schema::Game,
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

// Allow the small variations found on scans of square jewel cases.
const NEAR_SQUARE: u32 = 500;
const PS1_BOXES: &str =
    "https://api.github.com/repos/libretro-thumbnails/Sony_-_PlayStation/git/trees/";
const PS1_ASSETS: &str =
    "https://raw.githubusercontent.com/libretro-thumbnails/Sony_-_PlayStation/";

#[derive(Default, Deserialize, Serialize)]
struct Cache {
    distances: BTreeMap<String, u32>,
    legacy: BTreeMap<String, Vec<String>>,
    store: BTreeMap<String, String>,
}

type AtlasCovers = BTreeMap<String, BTreeMap<String, BTreeSet<String>>>;

fn atlas_covers(root: &Path) -> Result<AtlasCovers> {
    let mut index = AtlasCovers::new();
    for platform in ["ps4", "ps5"] {
        let path = root.join(format!(".tmp/games/_sources/atlas-{platform}.json.gz"));
        let feed: Value = serde_json::from_slice(&read_gzip(&path)?)?;
        for row in feed["games"]
            .as_object()
            .into_iter()
            .flat_map(|rows| rows.values())
        {
            if let (Some(name), Some(id)) = (row["name"].as_str(), row["igdb_cover"].as_str())
                && id.starts_with("co")
                && id.bytes().all(|ch| ch.is_ascii_alphanumeric())
            {
                index
                    .entry(platform.to_owned())
                    .or_default()
                    .entry(full_title_key(without_platform_label(name)))
                    .or_default()
                    .insert(format!(
                        "https://images.igdb.com/igdb/image/upload/t_original/{id}.jpg"
                    ));
            }
        }
    }
    Ok(index)
}

fn valid_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|ch| ch.is_ascii_hexdigit())
}

fn legacy_box_index(client: &ArtworkClient) -> Option<BTreeMap<String, Vec<String>>> {
    let tree: Value = client
        .get(format!("{PS1_BOXES}master"))
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .ok()?;
    let revision = tree["sha"].as_str().filter(|sha| valid_sha(sha))?;
    let directory = tree["tree"]
        .as_array()?
        .iter()
        .find(|entry| entry["path"] == "Named_Boxarts")?["sha"]
        .as_str()
        .filter(|sha| valid_sha(sha))?;
    let tree: Value = client
        .get(format!("{PS1_BOXES}{directory}"))
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .ok()?;
    if tree["truncated"] != false {
        return None;
    }

    let mut index = BTreeMap::<String, Vec<(u8, String)>>::new();
    for path in tree["tree"]
        .as_array()?
        .iter()
        .filter_map(|entry| entry["path"].as_str())
    {
        let Some((stem, qualifier)) = path
            .strip_suffix(".png")
            .and_then(|name| name.split_once(" ("))
        else {
            continue;
        };
        // A single region qualifier excludes demos, discs from multidisc sets,
        // revised artwork and alternate editions.
        let Some(region) = qualifier
            .strip_suffix(')')
            .filter(|region| !region.contains(['(', ')']))
        else {
            continue;
        };
        let priority = match region {
            "USA" => 0,
            "USA, Europe" | "World" => 1,
            "Europe" => 2,
            "Japan" => 3,
            _ => continue,
        };
        let mut url = Url::parse(&format!("{PS1_ASSETS}{revision}/Named_Boxarts/")).ok()?;
        url.path_segments_mut().ok()?.pop_if_empty().push(path);
        index
            .entry(full_title_key(stem))
            .or_default()
            .push((priority, url.into()));
    }
    Some(
        index
            .into_iter()
            .map(|(title, mut art)| {
                art.sort();
                (title, art.into_iter().map(|(_, url)| url).take(3).collect())
            })
            .collect(),
    )
}

#[derive(Deserialize)]
struct PlaytimeRelease {
    game_game_id: u32,
    game_game_name: String,
    game_release_world: String,
}

fn playtime_release_years(root: &Path) -> Result<BTreeMap<u32, (String, u16)>> {
    let input = match fs::File::open(root.join(".tmp/games/_sources/howlongtobeat-2025.zip")) {
        Ok(input) => input,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.into()),
    };
    let mut archive = zip::ZipArchive::new(input)?;
    let csv = archive.by_name("hltb_data.csv")?;
    if csv.size() > 96 * 1024 * 1024 {
        return Err("HowLongToBeat CSV exceeds 96 MiB".into());
    }
    let mut years = BTreeMap::new();
    for row in csv::Reader::from_reader(csv).deserialize::<PlaytimeRelease>() {
        let row = row?;
        if let Some(year) = year(&row.game_release_world) {
            years.insert(
                row.game_game_id,
                (full_title_key(&row.game_game_name), year),
            );
        }
    }
    Ok(years)
}

fn compatible_with_ps1(
    game: &Game,
    title: &str,
    playtime_years: &BTreeMap<u32, (String, u16)>,
) -> bool {
    let launch_year = year(&game.release_date);
    let playtime = game
        .how_long_to_beat_url
        .as_deref()
        .and_then(|url| {
            url.trim_end_matches('/')
                .rsplit('/')
                .next()?
                .parse::<u32>()
                .ok()
        })
        .and_then(|id| playtime_years.get(&id))
        .filter(|(name, _)| name == title)
        .map(|(_, year)| *year);
    launch_year
        .or(playtime)
        .is_none_or(|year| (1994..=2006).contains(&year))
}

fn parallel<T: Sync, R: Send + Sync>(
    jobs: &[T],
    workers: usize,
    work: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let results: Vec<_> = jobs.iter().map(|_| OnceLock::new()).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers.clamp(1, 24).min(jobs.len()) {
            scope.spawn(|| {
                while let Some((index, job)) = {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    jobs.get(index).map(|job| (index, job))
                } {
                    assert!(results[index].set(work(job)).is_ok());
                }
            });
        }
    });
    results
        .into_iter()
        .map(|result| result.into_inner().expect("cover job finished"))
        .collect()
}

fn has_near_square(urls: &[String], distances: &BTreeMap<String, u32>) -> bool {
    urls.iter()
        .any(|url| distance(url, distances) <= NEAR_SQUARE)
}

fn distance(url: &str, distances: &BTreeMap<String, u32>) -> u32 {
    distances.get(asset_key(url)).copied().unwrap_or(u32::MAX)
}

fn cover_title_id(url: &str) -> Option<&str> {
    if !store::image_host(
        url,
        &[
            "image.api.playstation.com",
            "cdn.orbispatches.com",
            "cdn.prosperopatches.com",
            "raw.githubusercontent.com",
        ],
    ) {
        return None;
    }
    url.split('/').find_map(|part| {
        let id = part.get(..9)?;
        let separator = part.as_bytes().get(9)?;
        (matches!(id.get(..4)?, "CUSA" | "PPSA")
            && id[4..].bytes().all(|ch| ch.is_ascii_digit())
            && matches!(separator, b'_' | b'.'))
        .then_some(id)
    })
}

fn select_cover(
    game: &mut Game,
    urls: &[String],
    distances: &BTreeMap<String, u32>,
    package_titles: &BTreeMap<String, BTreeSet<String>>,
) {
    let title = normalized_title(&game.title);
    let wrong_package = |url: &str| {
        cover_title_id(url).is_some_and(|id| {
            !game.playstation_title_ids.iter().any(|known| known == id)
                && package_titles
                    .get(id)
                    .is_some_and(|known| known.len() == 1 && !known.contains(&title))
        })
    };
    let current = (!wrong_package(&game.icon_url))
        .then(|| distance(&game.icon_url, distances))
        .unwrap_or(u32::MAX);
    let Some(best) = urls
        .iter()
        .filter(|url| !wrong_package(url))
        .min_by_key(|url| distance(url, distances))
    else {
        return;
    };
    let best_distance = distance(best, distances);
    // Keep the existing artwork when alternatives are equally good or rectangular.
    if best_distance > NEAR_SQUARE || best_distance >= current {
        return;
    }
    let mut seen = BTreeSet::from([asset_key(best)]);
    let (fallback, alternate) = {
        let mut fallbacks = [&game.icon_url, &game.icon_fallback_url]
            .into_iter()
            .chain(game.icon_alternate_url.iter())
            .filter(|url| !url.is_empty() && !wrong_package(url) && seen.insert(asset_key(url)))
            .cloned();
        (fallbacks.next().unwrap_or_default(), fallbacks.next())
    };
    game.icon_url.clone_from(best);
    game.icon_fallback_url = fallback;
    game.icon_alternate_url = alternate;
}

fn load_cache(path: &Path) -> Result<Cache> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Cache::default()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn apply(
    pool: &mut ArtworkPool,
    games: &mut [Game],
    sources: &[Value],
    canonical: &[usize],
    padrino: &Value,
    store_pages: &BTreeMap<String, Pages>,
    options: &PackageOptions,
) -> Result<()> {
    let refresh = options.refresh_covers || options.fetch_artwork;
    let path = options.root.join("data/.cache/square-covers.json");
    let mut cache = load_cache(&path)?;
    if !refresh && cache.distances.is_empty() {
        return Ok(());
    }
    if refresh && cache.legacy.is_empty() {
        let client = pool.client(Phase::Covers)?;
        if let Some(legacy) = legacy_box_index(&client) {
            cache.legacy = legacy;
        } else {
            eprintln!("Could not load the Libretro PlayStation cover index");
        }
    }

    let atlas = atlas_covers(&options.root)?;
    let playtime_years = if cache.legacy.is_empty() {
        BTreeMap::new()
    } else {
        playtime_release_years(&options.root)?
    };
    let by_id: BTreeMap<_, _> = sources
        .iter()
        .enumerate()
        .filter(|(i, _)| canonical[*i] == *i)
        .map(|(i, source)| (string(source, "id"), i))
        .collect();
    let mut padrino_by_id = BTreeMap::new();
    let mut padrino_by_title = BTreeMap::<_, BTreeSet<_>>::new();
    for game in padrino["games"].as_array().into_iter().flatten() {
        let Some(cover) = game
            .pointer("/art/cover")
            .and_then(Value::as_str)
            .filter(|url| url.starts_with("https://"))
        else {
            continue;
        };
        let id = string(game, "id");
        if !id.is_empty() {
            padrino_by_id.insert(id, cover);
        }
        let platform = string(game, "platform");
        let title = full_title_key(without_platform_label(string(game, "title")));
        if matches!(platform, "ps4" | "ps5") && !title.is_empty() {
            padrino_by_title
                .entry((platform, title))
                .or_default()
                .insert(cover);
        }
    }
    let mut package_titles = BTreeMap::<String, BTreeSet<String>>::new();
    for game in games.iter() {
        let name = normalized_title(&game.title);
        for id in &game.playstation_title_ids {
            package_titles
                .entry(id.clone())
                .or_default()
                .insert(name.clone());
        }
    }
    let mut source_covers = BTreeMap::<usize, BTreeSet<&str>>::new();
    for (index, source) in sources.iter().enumerate() {
        for field in ["cover", "coverFallback"] {
            if let Some(url) = source["metadata"][field]
                .as_str()
                .filter(|url| url.starts_with("https://"))
            {
                source_covers
                    .entry(canonical[index])
                    .or_default()
                    .insert(url);
            }
        }
    }

    let mut candidates = Vec::with_capacity(games.len());
    for game in games.iter() {
        let Some(&source_index) = by_id.get(game.orbit_id.as_str()) else {
            candidates.push(Vec::new());
            continue;
        };
        let source = &sources[source_index];
        let title = string(source, "title");
        let platform = source["platforms"][0].as_str().unwrap_or_default();
        let atlas = atlas.get(platform);
        let key = full_title_key(without_platform_label(title));
        let mut urls = Vec::new();
        let mut seen = BTreeSet::new();
        let mut add = |url: &str| {
            if !url.is_empty() && seen.insert(asset_key(url).to_owned()) {
                urls.push(url.to_owned());
            }
        };
        for url in [&game.icon_url, &game.icon_fallback_url]
            .into_iter()
            .chain(game.icon_alternate_url.iter())
        {
            add(url);
        }
        for url in game
            .playstation_title_ids
            .iter()
            .filter_map(|id| padrino_by_id.get(id.as_str()))
        {
            add(url);
        }
        if game.playstation_title_ids.is_empty()
            && let Some(urls) = padrino_by_title.get(&(platform, key.clone()))
            && urls.len() == 1
            && let Some(url) = urls.first()
        {
            add(url);
        }
        for url in source_covers.get(&source_index).into_iter().flatten() {
            add(url);
        }
        if let Some(url) = cache.store.get(&game.orbit_id) {
            add(url);
        }
        let display_key = full_title_key(&game.title);
        if let Some(ids) = atlas.and_then(|rows| rows.get(&key).or_else(|| rows.get(&display_key)))
            && ids.len() == 1
            && let Some(url) = ids.first()
        {
            add(url);
        } else if source["catalogues"] == serde_json::json!(["pspkg-ps4"])
            && game.playstation_title_ids.is_empty()
            && compatible_with_ps1(game, &key, &playtime_years)
            && !matches!(game.metacritic_platform.as_deref(), Some("ps4" | "ps5"))
            && key.chars().filter(|ch| ch.is_alphanumeric()).count() >= 5
            && let Some(artwork) = cache.legacy.get(&key)
        {
            for url in artwork {
                add(url);
            }
        }
        candidates.push(urls);
    }

    if refresh {
        let urls: Vec<_> = candidates
            .iter()
            .flatten()
            .filter_map(|url| {
                let key = asset_key(url);
                (!cache.distances.contains_key(key)).then_some(key)
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        eprintln!(
            "Checking dimensions for {} catalogue cover candidates",
            urls.len()
        );
        if !urls.is_empty() {
            let client = pool.client(Phase::Covers)?;
            let results = parallel(&urls, options.workers, |url| {
                store::cover_distance(&client, url)
            });
            for (url, result) in urls.into_iter().zip(results) {
                if result < u32::MAX {
                    cache.distances.insert(url.to_owned(), result);
                }
            }
        }
        let store_jobs: Vec<_> = games
            .iter()
            .zip(&candidates)
            .enumerate()
            .filter(|(_, (game, urls))| {
                !cache.store.contains_key(&game.orbit_id)
                    && !has_near_square(urls, &cache.distances)
            })
            .filter_map(|(index, (game, _))| {
                let title = string(&sources[*by_id.get(game.orbit_id.as_str())?], "title");
                [title, game.title.as_str()]
                    .into_iter()
                    .map(store::title_key)
                    .find_map(|name| {
                        let pages = store_pages
                            .get(&name)
                            .filter(|pages| pages.has_store_id())?;
                        Some((index, name, pages))
                    })
            })
            .collect();
        eprintln!(
            "Checking {} known PlayStation Store listings for square covers",
            store_jobs.len()
        );
        if !store_jobs.is_empty() {
            let client = pool.client(Phase::Covers)?;
            let results = parallel(
                &store_jobs,
                options.workers.min(8),
                |(index, name, pages)| {
                    let metadata = store::fetch(
                        &client,
                        pages,
                        &games[*index]
                            .playstation_title_ids
                            .iter()
                            .cloned()
                            .collect(),
                        name,
                    )
                    .ok()??;
                    let url = metadata.icon?;
                    let distance = store::cover_distance(&client, &url);
                    (distance <= NEAR_SQUARE).then_some((url, distance))
                },
            );
            for ((index, _, _), result) in store_jobs.into_iter().zip(results) {
                if let Some((url, distance)) = result {
                    cache.distances.insert(asset_key(&url).to_owned(), distance);
                    cache
                        .store
                        .insert(games[index].orbit_id.clone(), url.clone());
                    candidates[index].push(url);
                }
            }
        }
        let temp = path.with_extension("json.tmp");
        fs::write(&temp, serde_json::to_vec(&cache)?)?;
        fs::rename(temp, path)?;
    }

    for (game, urls) in games.iter_mut().zip(candidates) {
        select_cover(game, &urls, &cache.distances, &package_titles);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_a_nearer_square_and_rejects_a_mismatched_package() {
        let wide = "https://image.api.playstation.com/vulcan/wide.jpg".to_owned();
        let old = "https://cdn.orbispatches.com/titles/CUSA12345_hash/icon0.webp".to_owned();
        let square = "https://cdn.orbispatches.com/titles/CUSA54321_hash/icon0.webp".to_owned();
        let verified =
            BTreeMap::from([(old.clone(), 0), (square.clone(), 0), (wide.clone(), 4000)]);
        let photos = [wide.clone(), old.clone(), square.clone()];
        let mut game = Game {
            icon_url: old.clone(),
            icon_fallback_url: wide.clone(),
            title: "Correct Game".into(),
            playstation_title_ids: vec!["CUSA54321".into()],
            ..Game::default()
        };
        let titles = BTreeMap::from([(
            "CUSA12345".into(),
            BTreeSet::from(["different game".into()]),
        )]);
        select_cover(&mut game, &photos, &verified, &titles);
        assert_eq!(game.icon_url, square);
        assert_eq!(game.icon_fallback_url, wide);
        assert!(game.icon_alternate_url.is_none());
        select_cover(&mut game, &[old], &verified, &titles);
        assert_eq!(game.icon_url, square);
    }

    #[test]
    fn rejects_a_classic_cover_when_the_matching_provider_entry_is_newer() {
        let years = BTreeMap::from([(1234, ("fixture".into(), 2020))]);
        let current = Game {
            how_long_to_beat_url: Some("https://howlongtobeat.com/game/1234".into()),
            ..Game::default()
        };
        assert!(!compatible_with_ps1(&current, "fixture", &years));
    }

    #[test]
    fn only_uses_near_square_artwork_to_fill_a_gap() {
        let portrait = String::from("https://images.igdb.com/portrait.jpg");
        let square = String::from("https://images.igdb.com/square.jpg");
        let measured = BTreeMap::from([(portrait.clone(), 2500), (square.clone(), 125)]);
        let mut game = Game::default();
        select_cover(&mut game, &[portrait.clone()], &measured, &BTreeMap::new());
        assert!(game.icon_url.is_empty());
        select_cover(
            &mut game,
            &[portrait, square.clone()],
            &measured,
            &BTreeMap::new(),
        );
        assert_eq!(game.icon_url, square);
    }
}

use super::{
    game_metadata::title_ids,
    playstation_store::{LOCALIZED_CONCEPTS, patch_host, product_title_id, regional_products},
};
use crate::{
    PackageOptions, Result,
    categorize::full_title_key,
    collect::staged::string,
    io::{read_gzip, read_json, save_json},
    now_unix,
    schema::Game,
};
use reqwest::{StatusCode, blocking::Client};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};

const STORES: [(&str, &str, &str, &str); 8] = [
    ("en-us", "US", "USA", "USD"),
    ("en-gb", "GB", "EUR", "GBP"),
    ("ja-jp", "JP", "JPN", "JPY"),
    ("en-hk", "HK", "ASIA", "HKD"),
    ("ko-kr", "KR", "KOR", "KRW"),
    ("zh-hans-cn", "CN", "CHN", "CNY"),
    ("en-au", "AU", "EUR", "AUD"),
    ("pt-br", "BR", "USA", "BRL"),
];

fn strings(value: Option<&Value>) -> impl Iterator<Item = &str> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

pub(crate) fn declared_regions(value: &str) -> impl Iterator<Item = &'static str> + '_ {
    // Test the whole value first so geographic names containing spaces survive.
    let whole = region(value);
    whole.into_iter().chain(
        value
            .split([',', '/', '+', ';', '|', '&'])
            .filter(move |_| whole.is_none())
            .filter_map(region),
    )
}

fn region(value: &str) -> Option<&'static str> {
    match value
        .trim()
        .trim_matches(['[', ']', '(', ')'])
        .to_ascii_uppercase()
        .as_str()
    {
        "USA" | "US" | "NA" | "NTSC-U" | "NTSC-U/C" | "NORTH AMERICA" | "AMERICAS"
        | "UNITED STATES" | "CANADA" | "BRAZIL" | "LATAM" => Some("USA"),
        "EUR" | "EU" | "EUROPE" | "PAL" | "UK" | "GB" | "AU" | "AUS" | "AUSTRALIA" | "NZ"
        | "NEW ZEALAND" | "OCEANIA" => Some("EUR"),
        "JPN" | "JP" | "JAPAN" | "NTSC-J" => Some("JPN"),
        "ASIA" | "AS" | "ASI" | "HK" | "HONG KONG" | "SG" | "SINGAPORE" | "TW" | "TAIWAN" => {
            Some("ASIA")
        }
        "KOR" | "KR" | "KOREA" | "SOUTH KOREA" => Some("KOR"),
        "CHN" | "CN" | "CHINA" | "MAINLAND CHINA" => Some("CHN"),
        "WORLD" | "WORLDWIDE" | "GLOBAL" | "ALL REGIONS" => Some("WORLD"),
        _ => None,
    }
}

pub(crate) fn product_region(product: &str) -> Option<&'static str> {
    product_title_id(product)?;
    publisher_region(product.get(..2)?)
}

fn publisher_region(prefix: &str) -> Option<&'static str> {
    match prefix {
        "UP" => Some("USA"),
        "EP" => Some("EUR"),
        "JP" => Some("JPN"),
        "HP" => Some("ASIA"),
        "KP" => Some("KOR"),
        _ => None,
    }
}

fn cdn_region(url: &str, title_id: &str) -> Option<&'static str> {
    let path = url.strip_prefix("https://image.api.playstation.com/cdn/")?;
    let (publisher, path) = path.split_once('/')?;
    let (product, _) = path.split_once('/')?;
    let (id, suffix) = product.split_once('_')?;
    if id != title_id
        || suffix.len() != 2
        || !suffix.bytes().all(|byte| byte.is_ascii_digit())
        || publisher.len() != 6
        || !publisher.as_bytes()[2..].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    publisher_region(publisher.get(..2)?)
}

fn product_platform(product: &str) -> Option<&'static str> {
    match product_title_id(product)?.get(..4)? {
        "CUSA" => Some("ps4"),
        "PPSA" => Some("ps5"),
        _ => None,
    }
}

fn release_regions(source: &Value) -> BTreeSet<&'static str> {
    let mut regions: BTreeSet<_> = strings(source.get("releaseRegions"))
        .into_iter()
        .flat_map(declared_regions)
        .collect();
    for row in source["releases"].as_array().into_iter().flatten() {
        let categories = strings(row.get("categories"));
        let mut categories = categories.peekable();
        if categories.peek().is_some()
            && !categories.any(|category| {
                matches!(
                    category.to_ascii_lowercase().as_str(),
                    "game" | "base" | "full game"
                )
            })
        {
            continue;
        }
        regions.extend(
            strings(row.get("regions"))
                .into_iter()
                .flat_map(declared_regions),
        );
        for label in strings(row.get("labels")) {
            // Region labels in Padrino and Pegasus are an initial token.
            if let Some(prefix) = label.split_whitespace().next()
                && matches!(
                    prefix,
                    "USA" | "EUR" | "JPN" | "ASIA" | "KOR" | "CHN" | "HK" | "WORLD" | "WORLDWIDE"
                )
            {
                regions.extend(region(prefix));
            }
        }
    }
    regions
}

#[derive(Default)]
struct Listing {
    year: Option<u16>,
    products: BTreeSet<String>,
    concepts: BTreeSet<String>,
}

fn index(root: &Path) -> Result<BTreeMap<(&'static str, String), Vec<Listing>>> {
    let mut index = BTreeMap::<_, Vec<Listing>>::new();
    for platform in ["ps4", "ps5"] {
        let file = root.join(format!(".tmp/games/_sources/atlas-{platform}.json.gz"));
        if !file.is_file() {
            continue;
        }
        let data: Value = serde_json::from_slice(&read_gzip(&file)?)?;
        for row in data["games"]
            .as_object()
            .ok_or("Atlas games missing")?
            .values()
        {
            let title = full_title_key(string(row, "name"));
            if title.is_empty() {
                continue;
            }
            index.entry((platform, title)).or_default().push(Listing {
                year: row["release"]
                    .as_u64()
                    .and_then(|date| u16::try_from(date / 10000).ok()),
                products: strings(row.get("ps_product"))
                    .into_iter()
                    .filter(|product| product_platform(product) == Some(platform))
                    .map(str::to_owned)
                    .collect(),
                concepts: strings(row.get("ps"))
                    .into_iter()
                    .filter(|id| {
                        !id.is_empty() && id.len() <= 16 && id.bytes().all(|b| b.is_ascii_digit())
                    })
                    .map(str::to_owned)
                    .collect(),
            });
        }
    }
    Ok(index)
}

#[derive(Default)]
struct Evidence {
    regions: BTreeSet<&'static str>,
    platforms: BTreeSet<String>,
    concepts: BTreeSet<String>,
    title_ids: BTreeSet<String>,
}

#[derive(Deserialize, Serialize)]
struct Observation {
    checked_at: u64,
    #[serde(default)]
    checked_offers: bool,
    products: BTreeSet<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct RegionCache {
    storefronts: BTreeMap<String, BTreeMap<String, Observation>>,
    title_ids: BTreeMap<String, TitleObservation>,
}

#[derive(Deserialize, Serialize)]
struct TitleObservation {
    checked_at: u64,
    region: Option<String>,
}

fn fresh(checked: u64, positive: bool, now: u64) -> bool {
    let days = if positive { 30 } else { 2 };
    now.saturating_sub(checked) < days * 86400
}

fn patch_region(data: &Value, id: &str) -> Option<&'static str> {
    let mut regions = data["results"]
        .as_array()?
        .iter()
        .filter(|row| row["titleid"] == id)
        .filter_map(|row| region(string(row, "region")));
    let first = regions.next()?;
    regions.all(|other| other == first).then_some(first)
}

fn request_patch(
    client: &Client,
    id: &str,
    now: u64,
) -> std::result::Result<Option<TitleObservation>, reqwest::Error> {
    let Some(host) = patch_host(id) else {
        return Ok(None);
    };
    let response = client
        .get(format!("https://{host}/api/internal/search?term={id}"))
        .send()?
        .error_for_status()?;
    let mut body = Vec::new();
    if !response.status().is_success()
        || response
            .take(256 * 1024 + 1)
            .read_to_end(&mut body)
            .is_err()
        || body.len() > 256 * 1024
    {
        return Ok(None);
    }
    let Ok(data) = serde_json::from_slice::<Value>(&body) else {
        return Ok(None);
    };
    if data["success"] != true || !data["results"].is_array() {
        return Ok(None);
    }
    Ok(Some(TitleObservation {
        checked_at: now,
        region: patch_region(&data, id).map(str::to_owned),
    }))
}

fn request(
    client: &Client,
    concept: &str,
    locale: &str,
    currency: &str,
    now: u64,
) -> std::result::Result<Option<Observation>, reqwest::Error> {
    let response = client
        .get(format!(
            "https://store.playstation.com/{locale}/concept/{concept}"
        ))
        .send()?;
    let products = if response.status() == StatusCode::NOT_FOUND {
        BTreeSet::new()
    } else {
        let response = response.error_for_status()?;
        let mut body = String::new();
        if !response.status().is_success()
            || response
                .take(8 * 1024 * 1024 + 1)
                .read_to_string(&mut body)
                .is_err()
            || body.len() > 8 * 1024 * 1024
        {
            return Ok(None);
        }
        let Some(products) = regional_products(&body, concept, locale, currency) else {
            return Ok(None);
        };
        products
            .into_iter()
            .filter(|product| product_title_id(product).is_some())
            .collect()
    };
    Ok(Some(Observation {
        checked_at: now,
        checked_offers: true,
        products,
    }))
}

fn fetch_jobs<T: Sync, R: Send>(
    jobs: &[T],
    client: &Client,
    workers: usize,
    fetch: impl Fn(&Client, &T) -> std::result::Result<Option<R>, reqwest::Error> + Sync,
) -> Vec<(usize, R)> {
    let next = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let tasks = (0..workers.clamp(1, 6).min(jobs.len()))
            .map(|_| {
                let fetch = &fetch;
                scope.spawn(|| {
                    let mut found = Vec::new();
                    while !stopped.load(Ordering::Relaxed) {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(job) = jobs.get(index) else { break };
                        match fetch(client, job) {
                            Ok(Some(observation)) => found.push((index, observation)),
                            Err(error) if error.status() == Some(StatusCode::TOO_MANY_REQUESTS) => {
                                stopped.store(true, Ordering::Relaxed)
                            }
                            _ => {}
                        }
                    }
                    found
                })
            })
            .collect::<Vec<_>>();
        tasks
            .into_iter()
            .flat_map(|task| task.join().expect("region fetch worker"))
            .collect()
    })
}

fn refresh(
    cache: &mut RegionCache,
    concepts: &[String],
    ids: &[String],
    budget: usize,
    workers: usize,
) -> Result<usize> {
    let now = now_unix();
    let client = Client::builder()
        .timeout(Duration::from_secs(7))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("OrbitCatalogueStage/1.0 (public catalogue region metadata)")
        .build()?;
    let store_jobs = concepts
        .iter()
        .flat_map(|concept| {
            STORES
                .iter()
                .map(move |&(locale, country, _, currency)| (concept, locale, country, currency))
        })
        .filter(|&(concept, _, country, _)| {
            !cache
                .storefronts
                .get(concept)
                .and_then(|markets| markets.get(country))
                .is_some_and(|entry| {
                    entry.checked_offers && fresh(entry.checked_at, !entry.products.is_empty(), now)
                })
        })
        .take(budget / 2 + budget % 2)
        .collect::<Vec<_>>();
    let patch_jobs = ids
        .iter()
        .filter(|id| {
            patch_host(id).is_some()
                && !cache
                    .title_ids
                    .get(*id)
                    .is_some_and(|entry| fresh(entry.checked_at, entry.region.is_some(), now))
        })
        .take(budget - store_jobs.len())
        .collect::<Vec<_>>();

    let store_results = fetch_jobs(
        &store_jobs,
        &client,
        workers,
        |client, &(concept, locale, _, currency)| request(client, concept, locale, currency, now),
    );
    let patch_results = fetch_jobs(&patch_jobs, &client, workers, |client, id| {
        request_patch(client, id, now)
    });
    eprintln!(
        "Verified PlayStation storefront responses: {}/{}; patch database responses: {}/{}",
        store_results.len(),
        store_jobs.len(),
        patch_results.len(),
        patch_jobs.len()
    );
    let count = store_results.len() + patch_results.len();
    for (index, observation) in store_results {
        let (concept, _, country, _) = store_jobs[index];
        cache
            .storefronts
            .entry(concept.clone())
            .or_default()
            .insert(country.to_owned(), observation);
    }
    for (index, observation) in patch_results {
        cache
            .title_ids
            .insert(patch_jobs[index].clone(), observation);
    }
    Ok(count)
}

pub(crate) fn apply(
    games: &mut [Game],
    sources: &[Value],
    canonical: &[usize],
    padrino_pages: &Value,
    options: &PackageOptions,
) -> Result<()> {
    let root = &options.root;
    let index = index(root)?;
    // Index product IDs independently of name, since regional titles differ.
    let products_by_id: BTreeMap<_, BTreeSet<_>> = index
        .values()
        .flatten()
        .flat_map(|listing| listing.products.iter())
        .filter_map(|product| Some((product_title_id(product)?, product_region(product)?)))
        .fold(BTreeMap::new(), |mut map, (id, region)| {
            map.entry(id).or_insert_with(BTreeSet::new).insert(region);
            map
        });
    let mut evidence = BTreeMap::<_, Evidence>::new();
    for (position, source) in sources.iter().enumerate() {
        let item = evidence
            .entry(string(&sources[canonical[position]], "id"))
            .or_default();
        let ids = title_ids(source);
        item.title_ids.extend(ids.iter().cloned());
        item.concepts.extend(
            LOCALIZED_CONCEPTS
                .iter()
                .filter(|concept| ids.iter().any(|id| id == concept.title_id))
                .map(|concept| concept.concept_id.to_owned()),
        );
        item.regions.extend(release_regions(source));
        for id in &ids {
            item.regions.extend(
                products_by_id
                    .get(id.as_str())
                    .into_iter()
                    .flatten()
                    .copied(),
            );
            let art = ["cover", "coverFallback", "hero"]
                .into_iter()
                .map(|field| string(&source["metadata"], field));
            let screenshots = padrino_pages[id]["shots"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|shot| [string(shot, "url"), string(shot, "thumb")]);
            item.regions
                .extend(art.chain(screenshots).filter_map(|url| cdn_region(url, id)));
        }
        let year = string(&source["metadata"], "releaseDate")
            .get(..4)
            .and_then(|s| s.parse::<u16>().ok());
        for platform in strings(source.get("platforms")) {
            item.platforms.insert(platform.to_owned());
            let names =
                std::iter::once(string(source, "title")).chain(strings(source.get("aliases")));
            for name in names {
                let Some(listings) = index.get(&(platform, full_title_key(name))) else {
                    continue;
                };
                let mut matched = listings.iter().filter(|listing| {
                    listing.products.iter().any(|sku| {
                        product_title_id(sku).is_some_and(|id| ids.iter().any(|known| known == id))
                    }) || (listings.len() == 1
                        && year
                            .zip(listing.year)
                            .is_none_or(|(a, b)| a.abs_diff(b) <= 1))
                });
                let Some(listing) = matched.next().filter(|_| matched.next().is_none()) else {
                    continue;
                };
                item.regions.extend(
                    listing
                        .products
                        .iter()
                        .filter_map(|sku| product_region(sku)),
                );
                item.concepts.extend(listing.concepts.iter().cloned());
            }
        }
    }
    for (game, platform, concept) in [
        ("the-witcher-3-wild-hunt-ps5", "ps5", "204794"),
        ("disney-pixar-toy-story-retro-roundup", "ps5", "10017120"),
        (
            "disney-pixar-toy-story-retro-roundup-ps4",
            "ps4",
            "10017120",
        ),
    ] {
        if let Some(item) = evidence.get_mut(game)
            && item.platforms.contains(platform)
        {
            item.concepts.insert(concept.to_owned());
        }
    }
    let path = root.join("data/.cache/playstation-regions.json");
    let mut cache: RegionCache = if path.is_file() {
        serde_json::from_value(read_json(&path)?)?
    } else {
        RegionCache::default()
    };
    if let Some(budget) = options.region_request_limit.filter(|budget| *budget > 0) {
        let mut candidates: Vec<_> = games
            .iter()
            .filter_map(|game| {
                let item = evidence.get(game.orbit_id.as_str())?;
                Some((
                    item.regions.len(),
                    std::cmp::Reverse(game.metacritic_score),
                    &game.orbit_id,
                    &item.concepts,
                    &item.title_ids,
                ))
            })
            .collect();
        candidates.sort();
        let mut seen = BTreeSet::new();
        let targets = candidates
            .iter()
            .flat_map(|(_, _, _, concepts, _)| *concepts)
            .filter(|concept| seen.insert(*concept))
            .cloned()
            .collect::<Vec<_>>();
        seen.clear();
        let ids = candidates
            .iter()
            .flat_map(|(_, _, _, _, ids)| *ids)
            .filter(|id| seen.insert(*id))
            .cloned()
            .collect::<Vec<_>>();
        if refresh(&mut cache, &targets, &ids, budget, options.workers)? > 0 {
            fs::create_dir_all(path.parent().expect("cache parent"))?;
            let temp = path.with_extension(format!("{}.tmp", std::process::id()));
            save_json(&temp, &serde_json::to_value(&cache)?)?;
            fs::rename(temp, &path)?;
        }
    }
    for game in games {
        let Some(item) = evidence.get(game.orbit_id.as_str()) else {
            continue;
        };
        let mut regions = item.regions.clone();
        regions.extend(
            item.title_ids
                .iter()
                .filter_map(|id| region(cache.title_ids.get(id)?.region.as_deref()?)),
        );
        let mut countries = BTreeSet::new();
        for markets in item
            .concepts
            .iter()
            .filter_map(|concept| cache.storefronts.get(concept))
        {
            for (_, country, region, _) in STORES {
                if markets.get(country).is_some_and(|result| {
                    result.checked_offers
                        && result.products.iter().any(|sku| {
                            product_platform(sku)
                                .is_some_and(|platform| item.platforms.contains(platform))
                        })
                }) {
                    regions.insert(region);
                    countries.insert(country);
                }
            }
        }
        game.release_regions = regions.into_iter().map(str::to_owned).collect();
        game.playstation_store_countries = countries.into_iter().map(str::to_owned).collect();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn distinguishes_worldwide_from_unknown_and_ignores_non_game_labels() {
        let source = json!({
            "releaseRegions": ["EUR/JPN", "unknown"],
            "releases": [
                {"labels": ["USA Base", "World of Final Fantasy"], "categories": ["game"]},
                {"regions": ["ASIA"], "categories": ["dlc"]},
                {"labels": ["KOR Update"], "categories": ["update"]}
            ]
        });
        assert_eq!(
            release_regions(&source),
            BTreeSet::from(["EUR", "JPN", "USA"])
        );
        assert_eq!(
            declared_regions("All regions").collect::<Vec<_>>(),
            ["WORLD"]
        );
        assert!(declared_regions("").next().is_none());
    }

    #[test]
    fn regional_sources_use_complete_product_ids_and_exact_patch_results() {
        assert_eq!(
            product_region("JP3522-PPSA04025_00-0000000000GOTY12"),
            Some("JPN")
        );
        assert_eq!(
            product_platform("JP3522-PPSA04025_00-0000000000GOTY12"),
            Some("ps5")
        );
        assert_eq!(product_region("PPSA04025"), None);
        let result = json!({"results": [
            {"titleid": "CUSA10001", "region": "US"},
            {"titleid": "CUSA10002", "region": "EU"}
        ]});
        assert_eq!(patch_region(&result, "CUSA10002"), Some("EUR"));
        assert_eq!(patch_region(&result, "CUSA10003"), None);
    }

    #[test]
    fn cdn_region_requires_a_playstation_path_for_the_exact_title() {
        let us =
            "https://image.api.playstation.com/cdn/UP9000/CUSA00785_00/FREE_CONTENT/screenshot.jpg";
        assert_eq!(cdn_region(us, "CUSA00785"), Some("USA"));
        let asia = us.replace("UP9000", "HP9000");
        assert_eq!(cdn_region(&asia, "CUSA00785"), Some("ASIA"));
        assert_eq!(cdn_region(us, "CUSA00786"), None);
        let other_host = us.replace("image.api.playstation.com", "example.com");
        assert_eq!(cdn_region(&other_host, "CUSA00785"), None);
        assert_eq!(
            cdn_region(&us.replace("UP9000", "UPtest"), "CUSA00785"),
            None
        );
    }
}

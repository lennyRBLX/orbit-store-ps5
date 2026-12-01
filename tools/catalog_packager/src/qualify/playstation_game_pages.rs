use super::playstation_store::{game_page_key_art, image_host, title_key};
use crate::{Result, now_unix};
use flate2::read::GzDecoder;
use regex::Regex;
use reqwest::{
    StatusCode,
    blocking::Client,
    header::{ACCEPT_ENCODING, CONTENT_ENCODING},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    sync::{LazyLock, Mutex},
    time::Duration,
};

const SITE: &str = "https://www.playstation.com/en-us";
const GAMES: &str = "https://www.playstation.com/en-us/games/";
const REFRESH_AGE: u64 = 7 * 86400;

#[derive(Deserialize, Serialize)]
pub(super) struct KeyArt {
    url: Option<String>,
    checked_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    product_title_id: Option<String>,
    #[serde(default)]
    checked_store_hero: bool,
}

impl KeyArt {
    pub(super) fn matching_url(&self, title_ids: &[String]) -> Option<&str> {
        if self
            .product_title_id
            .as_ref()
            .is_some_and(|id| !title_ids.is_empty() && !title_ids.contains(id))
        {
            return None;
        }
        self.url.as_deref()
    }
}

fn pages(sitemap: &str) -> impl Iterator<Item = (&str, String)> {
    sitemap.split("<loc>").skip(1).filter_map(|entry| {
        let (url, _) = entry.split_once("</loc>")?;
        let slug = url.strip_prefix(GAMES)?.trim_end_matches('/');
        if slug.is_empty() || !slug.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
            return None;
        }
        Some((url, title_key(&slug.replace('-', " "))))
    })
}

fn marketing_hero(hero: &str) -> Option<String> {
    static PICTURES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)<script\b[^>]*>.*?</script>|<!--.*?-->|<picture\b[^>]*>.*?</picture>")
            .unwrap()
    });
    static SOURCES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"<source\b[^>]*\bsrcset="([^"\s]+)"[^>]*>"#).unwrap());
    static WIDTH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\?\$(\d+)px").unwrap());
    let picture = PICTURES
        .find_iter(hero)
        .map(|tag| tag.as_str())
        .find(|tag| tag.starts_with("<picture"))?;
    SOURCES
        .captures_iter(picture)
        .filter_map(|source| {
            let url = html_escape::decode_html_entities(source.get(1)?.as_str());
            if !image_host(
                &url,
                &["gmedia.playstation.com", "image.api.playstation.com"],
            ) {
                return None;
            }
            let width: u32 = WIDTH.captures(&url)?.get(1)?.as_str().parse().ok()?;
            let distance = width.abs_diff(1600);
            (width >= 1000).then_some((distance, width, url.into_owned()))
        })
        .min()
        .map(|(_, _, url)| url)
}

fn hero_content(document: &str) -> Option<&str> {
    static HERO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"<div\b[^>]*\bclass="game-hero__keyart"[^>]*>"#).unwrap());
    static ELEMENTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)<script\b[^>]*>.*?</script>|<!--.*?-->|</?div\b[^>]*>").unwrap()
    });
    let hero = &document[HERO.find(document)?.end()..];
    let mut nested = 0;
    for element in ELEMENTS.find_iter(hero) {
        if element.as_str().starts_with("<div") {
            nested += 1;
        } else if element.as_str().starts_with("</div") {
            if nested == 0 {
                return Some(&hero[..element.start()]);
            }
            nested -= 1;
        }
    }
    None
}

fn hero_image(
    document: &str,
    name: &str,
    title_ids: &BTreeSet<String>,
) -> Option<(String, Option<String>)> {
    static TITLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"<h1\b[^>]*(?:\bclass="[^"]*\bgame-title\b[^"]*"|\bdata-qa="mfe-game-title#name")[^>]*>([^<]+)</h1>"#,
        )
        .unwrap()
    });
    let title = TITLE.captures(document)?.get(1)?.as_str();
    let title = html_escape::decode_html_entities(title);
    if title_key(&title) != name {
        return None;
    }
    let hero = hero_content(document)?;
    let marketing = hero.split("class=\"game-hero__").next()?;
    marketing_hero(marketing)
        .map(|url| (url, None))
        .or_else(|| game_page_key_art(hero, &title, title_ids).map(|(url, id)| (url, Some(id))))
}

fn get(client: &Client, url: &str) -> Result<String> {
    let response = client
        .get(url)
        .header(ACCEPT_ENCODING, "gzip")
        .send()?
        .error_for_status()?;
    let compressed = response
        .headers()
        .get(CONTENT_ENCODING)
        .is_some_and(|value| value == "gzip");
    let reader: Box<dyn Read> = if compressed {
        Box::new(GzDecoder::new(response))
    } else {
        Box::new(response)
    };
    let mut body = String::new();
    reader.take(8 * 1024 * 1024).read_to_string(&mut body)?;
    Ok(body)
}

pub(super) fn collect(
    root: &Path,
    names: &BTreeMap<String, BTreeSet<String>>,
    online: bool,
    workers: usize,
) -> Result<BTreeMap<String, KeyArt>> {
    let file = root.join("data/.cache/playstation-game-key-art.json");
    let mut cache: BTreeMap<String, KeyArt> = match fs::read(&file) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error.into()),
    };
    if !online {
        return Ok(cache);
    }
    let now = now_unix();
    let client = Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("OrbitCatalogueStage/1.0 (public artwork)")
        .build()?;
    let sitemap = match get(&client, &format!("{SITE}/sitemap.xml")) {
        Ok(sitemap) => sitemap,
        Err(error) => {
            eprintln!("Public PlayStation sitemap unavailable, reusing cached key art: {error}");
            return Ok(cache);
        }
    };
    let mut jobs = BTreeMap::<String, Vec<&str>>::new();
    for (url, name) in pages(&sitemap) {
        if names.contains_key(&name)
            && !cache.get(&name).is_some_and(|row| {
                (row.url.is_some() || row.checked_store_hero)
                    && now.saturating_sub(row.checked_at) < REFRESH_AGE
            })
        {
            jobs.entry(name).or_default().push(url);
        }
    }
    let total = jobs.len();
    if total == 0 {
        return Ok(cache);
    }
    eprintln!("Refresh key art from {total} public PlayStation game pages");
    let jobs = Mutex::new(jobs.into_iter());
    let results = Mutex::new(BTreeMap::new());
    let attempted = AtomicUsize::new(0);
    let denials = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers.clamp(1, 6).min(total) {
            scope.spawn(|| {
                while denials.load(Ordering::Relaxed) < 6 {
                    let Some((name, urls)) = jobs.lock().expect("game page jobs").next() else {
                        break;
                    };
                    let mut art = None;
                    let mut retry = false;
                    for url in urls {
                        match get(&client, url) {
                            Ok(document) => {
                                denials.store(0, Ordering::Relaxed);
                                art = hero_image(&document, &name, &names[&name]);
                                if art.is_some() {
                                    break;
                                }
                            }
                            Err(error) => {
                                let status = error
                                    .downcast_ref::<reqwest::Error>()
                                    .and_then(reqwest::Error::status);
                                if status != Some(StatusCode::NOT_FOUND) {
                                    retry = true;
                                }
                                if matches!(
                                    status,
                                    Some(StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS)
                                ) {
                                    denials.fetch_add(1, Ordering::Relaxed);
                                    break;
                                }
                            }
                        }
                    }
                    if art.is_some() || !retry {
                        let (url, product_title_id) = match art {
                            Some((url, id)) => (Some(url), id),
                            None => (None, None),
                        };
                        results.lock().expect("game page results").insert(
                            name,
                            KeyArt {
                                url,
                                checked_at: now,
                                product_title_id,
                                checked_store_hero: true,
                            },
                        );
                    }
                    let count = attempted.fetch_add(1, Ordering::Relaxed) + 1;
                    if count % 100 == 0 {
                        eprintln!("Public PlayStation pages checked: {count}/{total}");
                    }
                }
            });
        }
    });
    let results = results.into_inner()?;
    let found = results.values().filter(|art| art.url.is_some()).count();
    let checked = results.len();
    let attempted = attempted.into_inner();
    eprintln!(
        "Public PlayStation key art: {found} found, {checked} checked, {attempted}/{total} attempted"
    );
    if !results.is_empty() {
        for (name, result) in results {
            let old = cache.get(&name).and_then(|art| art.url.as_ref());
            if result.url.is_some() || old.is_none() {
                cache.insert(name, result);
            } else if let Some(old) = cache.get_mut(&name) {
                old.checked_at = now;
            }
        }
        let temp = file.with_extension("json.tmp");
        fs::write(&temp, serde_json::to_vec(&cache)?)?;
        fs::rename(temp, file)?;
    }
    Ok(cache)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_sitemap_game_page_and_desktop_hero_source() {
        let sitemap = "<loc>https://www.playstation.com/en-us/games/fortnite/</loc>            <loc>https://www.playstation.com/en-us/games/fortnite/battle-pass/</loc>";
        assert_eq!(
            pages(sitemap).collect::<Vec<_>>(),
            vec![(
                "https://www.playstation.com/en-us/games/fortnite/",
                "fortnite".into()
            )]
        );
        let document = r#"<picture><source srcset="https://gmedia.playstation.com/logo?$1600px$"></picture>
            <div class="game-hero"><div class="game-hero__keyart"><div class="hero-overlay"></div><picture>
            <source srcset="https://gmedia.playstation.com/hero-large?$2400px$">
            <source srcset="https://gmedia.playstation.com/hero?$1600px$">
            <source srcset="https://gmedia.playstation.com/hero-mobile?$800px$">
            </picture></div><h1 class="game-title">Fortnite</h1>"#;
        let title_ids = BTreeSet::new();
        let pick = |document, name| hero_image(document, name, &title_ids).map(|(url, _)| url);
        assert_eq!(
            pick(document, "fortnite").as_deref(),
            Some("https://gmedia.playstation.com/hero?$1600px$")
        );
        let storefront_title = document.replace(
            r#"class="game-title""#,
            r#"class="psw-t-title-l" data-qa="mfe-game-title#name""#,
        );
        assert_eq!(
            pick(&storefront_title, "fortnite"),
            pick(document, "fortnite")
        );
        assert!(pick(document, "other game").is_none());
        assert!(
            pick(
                &document.replace("game-hero__keyart", "screenshots"),
                "fortnite"
            )
            .is_none()
        );
    }

    #[test]
    fn uses_only_matching_store_media_from_the_game_hero() {
        let document = r#"
            <div class="game-hero__keyart">
            <script id="env:hero" type="application/json">{"cache":{
                "Product:UP0102-CUSA10788_00-RXAC200000000001":{
                    "name":"Fixture Game",
                    "media":[
                        {"role":"BACKGROUND","type":"IMAGE","url":"https://image.api.playstation.com/background.jpg"},
                        {"role":"GAMEHUB_COVER_ART","type":"IMAGE","url":"https://image.api.playstation.com/gamehub.jpg"},
                        {"role":"EDITION_KEY_ART","type":"IMAGE","url":"https://image.api.playstation.com/key-art.jpg"}
                    ]
                },
                "Product:UP0102-CUSA10785_00-RXAC100000000001":{
                    "name":"Fixture Game Collection",
                    "media":[{"role":"EDITION_KEY_ART","type":"IMAGE","url":"https://image.api.playstation.com/collection.jpg"}]
                }
            }}</script>
            </div>
            <picture><source srcset="https://gmedia.playstation.com/cross-sell?$1600px$"></picture>
            <h1 class="game-title">Fixture Game</h1>"#;
        let expected_ids = BTreeSet::from(["CUSA10788".to_owned()]);
        let art = hero_image(document, "fixture game", &expected_ids);
        assert_eq!(
            art.as_ref().map(|(url, id)| (url.as_str(), id.as_deref())),
            Some((
                "https://image.api.playstation.com/key-art.jpg",
                Some("CUSA10788")
            ))
        );
        let wrong_ids = BTreeSet::from(["CUSA10785".to_owned()]);
        assert!(hero_image(document, "fixture game", &wrong_ids).is_none());
        let ambiguous = document.replace(
            r#""name":"Fixture Game Collection""#,
            r#""name":"Fixture Game""#,
        );
        assert!(hero_image(&ambiguous, "fixture game", &BTreeSet::new()).is_none());
        assert_eq!(hero_image(&ambiguous, "fixture game", &expected_ids), art);
        let conflicting_title = document.replace(
            r#""name":"Fixture Game""#,
            r#""name":"Fixture Game Deluxe Edition""#,
        );
        assert!(hero_image(&conflicting_title, "fixture game", &expected_ids).is_none());
        let with_marketing_hero = document.replacen(
            "</script>",
            r#"</script><picture><source srcset="https://gmedia.playstation.com/hero?$1600px$"></picture>"#,
            1,
        );
        assert_eq!(
            hero_image(&with_marketing_hero, "fixture game", &expected_ids),
            Some(("https://gmedia.playstation.com/hero?$1600px$".into(), None))
        );
    }

    #[test]
    fn keeps_legacy_marketing_cache_entries_and_validates_cached_store_ids() {
        let mut art: KeyArt = serde_json::from_str(
            r#"{"url":"https://gmedia.playstation.com/hero?$1600px$","checked_at":1}"#,
        )
        .unwrap();
        let game_ids = ["CUSA10788".to_owned()];
        assert_eq!(
            art.matching_url(&game_ids),
            Some("https://gmedia.playstation.com/hero?$1600px$")
        );
        art.product_title_id = Some("CUSA10785".to_owned());
        assert!(art.matching_url(&game_ids).is_none());
    }
}

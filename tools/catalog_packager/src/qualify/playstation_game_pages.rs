use super::playstation_store::{image_host, title_key};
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
    pub url: Option<String>,
    checked_at: u64,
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

fn hero_image(document: &str, name: &str) -> Option<String> {
    static TITLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"<h1\b[^>]*(?:\bclass="[^"]*\bgame-title\b[^"]*"|\bdata-qa="mfe-game-title#name")[^>]*>([^<]+)</h1>"#,
        )
        .unwrap()
    });
    static SOURCES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"<source\b[^>]*\bsrcset="([^"\s]+)"[^>]*>"#).unwrap());
    static WIDTH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\?\$(\d+)px").unwrap());
    let title = TITLE.captures(document)?.get(1)?.as_str();
    if title_key(&html_escape::decode_html_entities(title)) != name {
        return None;
    }
    let (_, hero) = document.split_once("class=\"game-hero__keyart\"")?;
    let hero = hero.split("class=\"game-hero__").next()?;
    let (_, picture) = hero.split_once("<picture")?;
    let (picture, _) = picture.split_once("</picture>")?;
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
    names: BTreeSet<&str>,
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
        if names.contains(name.as_str())
            && !cache
                .get(&name)
                .is_some_and(|row| now.saturating_sub(row.checked_at) < REFRESH_AGE)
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
                                art = hero_image(&document, &name);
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
                        results.lock().expect("game page results").insert(
                            name,
                            KeyArt {
                                url: art,
                                checked_at: now,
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
            <div class="game-hero"><div class="game-hero__keyart"><picture>
            <source srcset="https://gmedia.playstation.com/hero-large?$2400px$">
            <source srcset="https://gmedia.playstation.com/hero?$1600px$">
            <source srcset="https://gmedia.playstation.com/hero-mobile?$800px$">
            </picture></div><h1 class="game-title">Fortnite</h1>"#;
        assert_eq!(
            hero_image(document, "fortnite").as_deref(),
            Some("https://gmedia.playstation.com/hero?$1600px$")
        );
        let storefront_title = document.replace(
            r#"class="game-title""#,
            r#"class="psw-t-title-l" data-qa="mfe-game-title#name""#,
        );
        assert_eq!(
            hero_image(&storefront_title, "fortnite"),
            hero_image(document, "fortnite")
        );
        assert!(hero_image(document, "other game").is_none());
        assert!(
            hero_image(
                &document.replace("game-hero__keyart", "screenshots"),
                "fortnite"
            )
            .is_none()
        );
    }
}

use super::artwork::ArtworkClient;
use crate::{
    Result,
    categorize::{full_title_key, normalized_title, without_platform_label},
    io::read_gzip,
};
use flate2::read::GzDecoder;
use image::{DynamicImage, ImageReader, Limits};
use regex::Regex;
use reqwest::{
    StatusCode, Url,
    header::{ACCEPT_ENCODING, CONTENT_ENCODING},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{Cursor, Read},
    path::Path,
    sync::LazyLock,
};

const IMAGE_HOST: &str = "image.api.playstation.com";
const STORE: &str = "https://store.playstation.com/en-us";
const KEY_ART_ROLES: &[&str] = &[
    "EDITION_KEY_ART",
    "GAMEHUB_COVER_ART",
    "SIXTEEN_BY_NINE_BANNER",
];

pub(super) fn product_title_id(product: &str) -> Option<&str> {
    static ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A[A-Z]{2}[0-9]{4}-((?:CUSA|PPSA)[0-9]{5})_[0-9]{2}-[A-Z0-9]{16}\z").unwrap()
    });
    Some(ID.captures(product)?.get(1)?.as_str())
}

pub(super) fn product_url(product: &str, title_ids: &[String]) -> Option<String> {
    let id = product_title_id(product)?;
    title_ids
        .iter()
        .any(|known| known == id)
        .then(|| format!("{STORE}/product/{product}"))
}

pub(super) fn product_platform(product: &str) -> Option<&'static str> {
    match &product_title_id(product)?[..4] {
        "CUSA" => Some("ps4"),
        "PPSA" => Some("ps5"),
        _ => None,
    }
}

pub(super) fn patch_host(id: &str) -> Option<&'static str> {
    let (prefix, digits) = id.as_bytes().split_at_checked(4)?;
    if digits.len() != 5 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    match prefix {
        b"CUSA" => Some("orbispatches.com"),
        b"PPSA" => Some("prosperopatches.com"),
        _ => None,
    }
}

// These Japanese and US listings share their Store concepts. The US listings
// include an arcade collection label that the catalogue leaves out.
pub(super) struct LocalizedConcept {
    pub title_id: &'static str,
    pub concept_id: &'static str,
    title: &'static str,
    store_title: &'static str,
}

pub(super) const LOCALIZED_CONCEPTS: [LocalizedConcept; 2] = [
    LocalizedConcept {
        title_id: "CUSA29482",
        concept_id: "10003453",
        title: "Flying Fire Shark",
        store_title: "Toaplan Arcade Garage: Flying Fire Shark",
    },
    LocalizedConcept {
        title_id: "CUSA19280",
        concept_id: "10000481",
        title: "Kyukyoku TigerHeli",
        store_title: "Kyukyoku TigerHeli -TOAPLAN ARCADE GARAGE-",
    },
];

pub(super) struct VerifiedArtwork {
    title_ids: &'static [&'static str],
    product_id: &'static str,
    pub cover: &'static str,
    pub logo: &'static str,
}

// US Store standard editions verified against the catalogue's title IDs.
const VERIFIED_ARTWORK: [(&str, VerifiedArtwork); 4] = [
    (
        "ancient weapon holly",
        VerifiedArtwork {
            title_ids: &["PPSA18126", "PPSA18127"],
            product_id: "UP6687-PPSA18127_00-HOLLYMAINGAME001",
            cover: "https://image.api.playstation.com/vulcan/ap/rnd/202402/0809/8fe68cbd7805ccffcd71583d093ec6e0757365398f3dfb8e.png",
            logo: "https://image.api.playstation.com/vulcan/ap/rnd/202402/0809/3b4bbfc43ad7d2c5d778b6c28d70fdae4c95ec9c14da143c.png",
        },
    ),
    (
        "lego star wars the skywalker saga",
        VerifiedArtwork {
            title_ids: &["CUSA13793", "PPSA01864", "PPSA01865"],
            product_id: "UP1018-PPSA01864_00-LEGOSWTSS0000000",
            cover: "https://image.api.playstation.com/vulcan/ap/rnd/202112/2121/qrpfY71rsvMn6beyjgStw3cH.png",
            logo: "https://image.api.playstation.com/vulcan/ap/rnd/202201/1421/ZcuObJV0HGTns23HyKxRhteB.png",
        },
    ),
    (
        "marvels wolverine",
        VerifiedArtwork {
            title_ids: &["PPSA03671"],
            product_id: "UP9000-PPSA03671_00-MARVELSWOLVERINE",
            cover: "https://image.api.playstation.com/vulcan/ap/rnd/202605/2215/a69481c5fa50fe19f42896d84fb7cbf37ab8646801a93322.png",
            logo: "https://image.api.playstation.com/vulcan/ap/rnd/202605/2221/138a43d4b2f11689777038ed1502795eff0241e2d6d78b1e.png",
        },
    ),
    (
        "nba 2k27",
        VerifiedArtwork {
            title_ids: &["PPSA35889"],
            product_id: "UP1001-PPSA35889_00-NBA2K27000000000",
            cover: "https://image.api.playstation.com/vulcan/ap/rnd/202606/2913/4a31f711e2ff460cd44ad646983f36533278cea61f639be9.png",
            logo: "https://image.api.playstation.com/vulcan/ap/rnd/202607/0109/a8b172ba27400b42c9fd85878c03b1b1960a4c6676145937.png",
        },
    ),
];

pub(super) fn verified_artwork(
    name: &str,
    title_ids: &[String],
) -> Option<&'static VerifiedArtwork> {
    VERIFIED_ARTWORK
        .iter()
        .find(|(title, art)| {
            *title == name
                && title_ids
                    .iter()
                    .any(|id| art.title_ids.contains(&id.as_str()))
        })
        .map(|(_, art)| art)
}

pub(super) fn is_store_cover(url: &str) -> bool {
    url.starts_with("https://image.api.playstation.com/vulcan/") && image_host(url, &[IMAGE_HOST])
}

pub(super) fn title_key(title: &str) -> String {
    // Unicode decomposition expands trademark marks into letters.
    let title = title.replace(['™', '®', '©', '℠'], "");
    normalized_title(title.trim_end_matches(" PS4 & PS5"))
}

#[derive(Default)]
pub(super) struct Pages {
    concepts: BTreeSet<String>,
    products: BTreeSet<String>,
    localized_concept: Option<(&'static LocalizedConcept, String)>,
    verified_product: Option<&'static VerifiedArtwork>,
    pub developer: Option<String>,
}

impl Pages {
    pub fn has_store_id(&self) -> bool {
        self.verified_product.is_some()
            || self.localized_concept.is_some()
            || !self.concepts.is_empty()
            || !self.products.is_empty()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct Metadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_id: Option<String>,
    pub icon: Option<String>,
    pub background: Option<String>,
    // Keep previously cached Store art as a fallback for titles without a public game page.
    pub key_art: Option<String>,
    pub previews: Vec<String>,
    pub developer: Option<String>,
    pub maturity_label: Option<String>,
    pub rating: Option<(f32, u32)>,
    pub release_date: Option<String>,
    pub theme_color: Option<String>,
    #[serde(default)]
    theme_source: Option<String>,
    pub logo: Option<String>,
}

impl Metadata {
    fn theme_asset(&self) -> Option<&str> {
        self.key_art
            .as_ref()
            .or(self.background.as_ref())
            .or_else(|| self.previews.first())
            .or(self.icon.as_ref())
            .map(String::as_str)
    }

    pub fn needs_theme_sample(&self) -> bool {
        self.theme_asset()
            .is_some_and(|url| self.theme_source.as_deref() != Some(url))
    }

    pub fn sample_theme(&mut self, client: &ArtworkClient) {
        if !self.needs_theme_sample() {
            return;
        }
        if let Some(url) = self.theme_asset()
            && let Some(image) = sample(client, url, true).and_then(|image| image.decode().ok())
        {
            self.theme_source = Some(url.to_owned());
            self.theme_color = theme_color(image);
        }
    }
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

pub(super) fn atlas_index(root: &Path) -> Result<BTreeMap<String, Pages>> {
    let mut index = BTreeMap::<String, Pages>::new();
    for platform in ["ps4", "ps5"] {
        let path = root.join(format!(".tmp/games/_sources/atlas-{platform}.json.gz"));
        let feed: Value = serde_json::from_slice(&read_gzip(&path)?)?;
        for row in feed["games"]
            .as_object()
            .ok_or("Atlas games missing")?
            .values()
        {
            let name = title_key(row["name"].as_str().unwrap_or(""));
            if name.is_empty() {
                continue;
            }
            let pages = index.entry(name).or_default();
            pages.concepts.extend(
                strings(&row["ps"])
                    .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
                    .map(str::to_owned),
            );
            pages.products.extend(
                strings(&row["ps_product"])
                    .filter(|id| {
                        id.len() <= 64
                            && id.contains('_')
                            && id.bytes().all(|byte| {
                                byte.is_ascii_uppercase()
                                    || byte.is_ascii_digit()
                                    || matches!(byte, b'-' | b'_')
                            })
                    })
                    .map(str::to_owned),
            );
            let developers: BTreeSet<_> = row["developers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| item.get(1)?.as_str())
                .filter(|name| !name.is_empty())
                .collect();
            if !developers.is_empty() && pages.developer.is_none() {
                pages.developer = Some(developers.into_iter().collect::<Vec<_>>().join(", "));
            }
        }
    }
    // These catalogue names are also used by older games. Use the verified
    // PS4 Store products for the modern releases.
    for (title, product) in [
        ("family feud", "UP0001-CUSA17876_00-FAMILYFEUDTVSHOW"),
        ("wheel of fortune", "UP0001-CUSA09059_00-WHEELOFFORTUNE01"),
    ] {
        index
            .entry(title.into())
            .or_default()
            .products
            .insert(product.into());
    }
    for (title, concept) in [
        ("phantom blade zero", "10017620"),
        ("disney pixar toy story retro roundup", "10017120"),
    ] {
        index
            .entry(title.into())
            .or_default()
            .concepts
            .insert(concept.into());
    }
    for concept in &LOCALIZED_CONCEPTS {
        index
            .entry(title_key(concept.title))
            .or_default()
            .localized_concept = Some((concept, title_key(concept.store_title)));
    }
    for (name, artwork) in &VERIFIED_ARTWORK {
        index
            .entry((*name).to_owned())
            .or_default()
            .verified_product = Some(artwork);
    }
    Ok(index)
}

// Atlas can index a game under a short name. Each candidate still needs
// confirmation from the official product page using the full catalogue title.
pub(super) fn shorter_title_products<'a>(
    index: &'a BTreeMap<String, Pages>,
    name: &'a str,
    title_ids: &'a BTreeSet<String>,
    platforms: &'a BTreeSet<String>,
) -> impl Iterator<Item = (&'a str, Option<&'a str>)> {
    name.rmatch_indices(' ')
        .map(|(end, _)| &name[..end])
        .take_while(|prefix| prefix.len() >= 6 && prefix.contains(' '))
        .filter_map(|prefix| index.get(prefix))
        .flat_map(|pages| {
            pages
                .products
                .iter()
                .filter(|product| {
                    if title_ids.is_empty() {
                        product_platform(product)
                            .is_some_and(|platform| platforms.contains(platform))
                    } else {
                        product_title_id(product).is_some_and(|id| title_ids.contains(id))
                    }
                })
                .map(|id| (id.as_str(), pages.developer.as_deref()))
        })
}

fn script(document: &str, start: &str) -> Option<Value> {
    let (_, script) = document.split_once(start)?;
    let (_, body) = script.split_once('>')?;
    serde_json::from_str(body.split_once("</script>")?.0).ok()
}

// Concepts are shared across regional storefronts. Keep only product IDs
// attached to the requested concept's own purchase data.
pub(super) fn regional_products(
    html: &str,
    concept: &str,
    locale: &str,
    currency: &str,
) -> Option<BTreeSet<String>> {
    let page = script(html, r#"<script id="__NEXT_DATA__""#)?;
    if page.pointer("/props/pageProps/locale")?.as_str()? != locale {
        return None;
    }
    let cta = page
        .pointer("/props/pageProps/batarangs/cta/text")?
        .as_str()?;
    let data = script(cta, "<script ")?;
    let cache = data["cache"].as_object()?;
    let concept_key = format!("Concept:{concept}");
    let record = cache.get(&concept_key)?;
    Some(
        record["products"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(record.get("defaultProduct"))
            .filter_map(|product| product["__ref"].as_str())
            .filter(|key| {
                let Some(product) = cache.get(*key) else {
                    return false;
                };
                product.pointer("/concept/__ref").and_then(Value::as_str)
                    == Some(concept_key.as_str())
                    && product["webctas"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|entry| cache.get(entry["__ref"].as_str()?))
                        .any(|offer| {
                            // The Store sometimes shows the same product ID in several
                            // countries. A localized offer identifies the actual market.
                            matches!(
                                offer["type"].as_str(),
                                Some(
                                    "ADD_TO_CART"
                                        | "PRE_ORDER"
                                        | "BUY_NOW"
                                        | "ADD_TO_LIBRARY"
                                        | "DOWNLOAD"
                                )
                            ) && offer.pointer("/price/currencyCode").and_then(Value::as_str)
                                == Some(currency)
                        })
            })
            .filter_map(|key| key.strip_prefix("Product:").map(str::to_owned))
            .collect(),
    )
}

fn image_url_for_hosts(url: &str, hosts: &[&str]) -> Option<Url> {
    if url.len() >= 2048 {
        return None;
    }
    Url::parse(url).ok().filter(|parsed| {
        parsed.scheme() == "https"
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.port().is_none()
            && parsed.host_str().is_some_and(|host| hosts.contains(&host))
    })
}

pub(super) fn image_host(url: &str, hosts: &[&str]) -> bool {
    image_url_for_hosts(url, hosts).is_some()
}

fn media(record: &Value) -> impl Iterator<Item = &Value> {
    [
        record.pointer("/personalizedMeta/media"),
        record.get("media"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_array)
    .flatten()
}

fn image_url(media: &Value) -> Option<&str> {
    media["url"]
        .as_str()
        .filter(|url| media["type"] == "IMAGE" && image_host(url, &[IMAGE_HOST]))
}

fn image_role(roles: &[&str], records: [Option<&Value>; 2]) -> Option<String> {
    roles
        .iter()
        .find_map(|role| {
            records
                .into_iter()
                .flatten()
                .flat_map(media)
                .filter(|item| item["role"] == *role)
                .find_map(image_url)
        })
        .map(str::to_owned)
}

pub(super) fn game_page_key_art(
    hero: &str,
    page_title: &str,
    title_ids: &BTreeSet<String>,
) -> Option<(String, String)> {
    let section = script(hero, r#"<script id="env:"#)?;
    let cache = section["cache"].as_object()?;
    let page_title = full_title_key(without_platform_label(page_title));
    let products: BTreeMap<_, _> = cache
        .iter()
        .filter_map(|(key, product)| {
            let id = product_title_id(key.strip_prefix("Product:")?)?;
            let title = product["name"].as_str()?;
            ((title_ids.is_empty() || title_ids.contains(id))
                && full_title_key(without_platform_label(title)) == page_title)
                .then_some((key.as_str(), (id, product)))
        })
        .collect();
    let defaults: BTreeSet<_> = cache
        .iter()
        .filter(|(key, _)| key.starts_with("Concept:"))
        .filter_map(|(_, concept)| concept.pointer("/defaultProduct/__ref")?.as_str())
        .filter(|key| products.contains_key(*key))
        .collect();
    let (id, product) = if defaults.len() == 1 {
        *products.get(defaults.first()?)?
    } else if defaults.is_empty() && products.len() == 1 {
        *products.values().next()?
    } else {
        return None;
    };
    Some((
        image_role(KEY_ART_ROLES, [Some(product), None])?,
        id.to_owned(),
    ))
}

pub(super) fn asset_key(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

fn parse<'a>(
    html: &str,
    kind: &str,
    id: &str,
    names: impl IntoIterator<Item = &'a str>,
) -> Option<Metadata> {
    let page = script(html, r#"<script id="__NEXT_DATA__""#)?;
    let batarangs = &page["props"]["pageProps"]["batarangs"];
    let cache = |section: &str| {
        let html = batarangs[section]["text"].as_str()?;
        script(html, "<script ")?.get_mut("cache").map(Value::take)
    };
    let background = cache("background-image")?;
    let key = format!("{kind}:{id}");
    let record = background.get(&key)?;
    let store_name = record["name"].as_str()?;
    let store_key = title_key(store_name);
    if !names.into_iter().any(|name| name == store_key) {
        return None;
    }

    let product_key = (kind == "Product")
        .then_some(key.as_str())
        .or_else(|| record.pointer("/defaultProduct/__ref")?.as_str());
    let concept = if kind == "Concept" {
        Some(record)
    } else {
        record
            .pointer("/concept/__ref")
            .and_then(Value::as_str)
            .and_then(|key| background.get(key))
            .filter(|concept| concept["name"] == store_name)
    };
    let product = product_key.and_then(|key| background.get(key));
    let records = || concept.into_iter().chain(product);
    let artwork_records = if kind == "Product" {
        [product, concept]
    } else {
        [concept, product]
    };

    let product_entry = |section| cache(section)?.get_mut(product_key?).map(Value::take);
    let previews = {
        let carousel = product_entry("media-carousel");
        let mut screenshot_keys = BTreeSet::new();
        carousel
            .as_ref()
            .into_iter()
            .chain(records())
            .flat_map(media)
            .filter(|item| item["role"] == "SCREENSHOT")
            .filter_map(image_url)
            .filter(|url| screenshot_keys.insert(asset_key(url)))
            .take(64)
            .map(str::to_owned)
            .collect()
    };

    let title = product_entry("game-title");
    let product_title = title.as_ref();
    let rating_of = |product: &Value| {
        let star = product.get("starRating")?;
        let average = star["averageRating"].as_f64()?;
        let count = u32::try_from(star["totalRatingsCount"].as_u64()?).ok()?;
        ((0.0..=5.0).contains(&average) && count > 0).then_some((average as f32, count))
    };
    let rating = product_title
        .and_then(rating_of)
        .or_else(|| product_entry("star-rating").as_ref().and_then(rating_of));
    let info = product_entry("info");
    let product_info = info.as_ref();
    let exact_date = |value: &Value| {
        let raw = value.as_str()?.get(..10)?;
        chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()?;
        Some(raw.to_owned())
    };
    let release_date = cache("cta")
        .as_ref()
        .and_then(|cache| cache.get(&key))
        .map(|entry| &entry["releaseDate"])
        .filter(|date| date["type"] == "DAY_MONTH_YEAR")
        .and_then(|date| exact_date(&date["value"]))
        .or_else(|| {
            product_info
                .into_iter()
                .chain(product_title)
                .find_map(|product| exact_date(&product["releaseDate"]))
        });
    let developer = product_info
        .into_iter()
        .chain(product_title)
        .chain(records())
        .find_map(|product| {
            product["developerName"]
                .as_str()
                .filter(|name| !name.is_empty())
        })
        .map(str::to_owned);
    drop(info);
    drop(title);
    let maturity_label = product_entry("content-rating")
        .as_ref()
        .and_then(|product| product.pointer("/contentRating/description")?.as_str())
        .filter(|label| !label.is_empty())
        .map(str::to_owned);

    Some(Metadata {
        title: Some(store_name.to_owned()),
        product_id: product_key
            .and_then(|key| key.strip_prefix("Product:"))
            .filter(|id| product_title_id(id).is_some())
            .map(str::to_owned),
        icon: image_role(&["MASTER", "ICON"], artwork_records),
        background: image_role(
            &[
                "BACKGROUND_LAYER_ART",
                "BACKGROUND",
                "GAMEHUB_COVER_ART",
                "SIXTEEN_BY_NINE_BANNER",
            ],
            artwork_records,
        ),
        key_art: image_role(KEY_ART_ROLES, artwork_records),
        previews,
        developer,
        maturity_label,
        rating,
        release_date,
        logo: image_role(&["LOGO"], artwork_records),
        theme_color: None,
        theme_source: None,
    })
}

fn sample(
    client: &ArtworkClient,
    source: &str,
    resize: bool,
) -> Option<ImageReader<Cursor<Vec<u8>>>> {
    const MAX: u64 = 256 * 1024;
    let mut url = Url::parse(source).ok()?;
    if resize && url.host_str() == Some(IMAGE_HOST) {
        url.set_query(Some("w=96"));
    }
    let response = client.get(url).send().ok()?.error_for_status().ok()?;
    let mut bytes = Vec::new();
    response.take(MAX).read_to_end(&mut bytes).ok()?;
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(24 * 1024 * 1024);
    reader.limits(limits);
    Some(reader)
}

pub(super) fn square_distance(width: u32, height: u32) -> u32 {
    (10_000 * u64::from(width.abs_diff(height)) / u64::from(width.max(height).max(1))) as u32
}

pub(super) fn is_package_icon(url: &str) -> bool {
    asset_key(url)
        .rsplit('/')
        .next()
        .is_some_and(|name| name.starts_with("icon0."))
}

pub(super) fn cover_distance(client: &ArtworkClient, url: &str) -> u32 {
    let Some(key) = image_url_for_hosts(
        url,
        &[
            IMAGE_HOST,
            "images.igdb.com",
            "cdn.orbispatches.com",
            "cdn.prosperopatches.com",
            "shared.akamai.steamstatic.com",
            "cdn.akamai.steamstatic.com",
            "shared.fastly.steamstatic.com",
            "raw.githubusercontent.com",
            "upload.wikimedia.org",
            "apollo2.dl.playstation.net",
            "gmedia.playstation.com",
            "pegasus-dl.dev",
        ],
    ) else {
        return u32::MAX;
    };
    client
        .measure_cover(key, || {
            let (width, height) = sample(client, url, false)?.into_dimensions().ok()?;
            Some(square_distance(width, height))
        })
        .unwrap_or(u32::MAX)
}

// Group neighboring RGB colors and favor visible, colorful pixels for the shadow.
fn theme_color(image: DynamicImage) -> Option<String> {
    let mut bins = [(0u64, [0u64; 3], 0u64); 512];
    for pixel in image.thumbnail(64, 64).to_rgba8().pixels() {
        let [r, g, b, alpha] = pixel.0;
        let high = r.max(g).max(b);
        let low = r.min(g).min(b);
        if alpha < 128 || high < 24 {
            continue;
        }
        let index = usize::from(r / 32) * 64 + usize::from(g / 32) * 8 + usize::from(b / 32);
        let (weight, sum, count) = &mut bins[index];
        *weight += 16 + u64::from(high - low);
        *count += 1;
        for (total, channel) in sum.iter_mut().zip([r, g, b]) {
            *total += u64::from(channel);
        }
    }
    let (_, [r, g, b], count) = bins.into_iter().max_by_key(|bin| bin.0)?;
    (count > 0).then(|| format!("#{:02X}{:02X}{:02X}", r / count, g / count, b / count))
}

fn read_page(client: &ArtworkClient, url: &str, limit: u64) -> reqwest::Result<Option<String>> {
    let response = client.get(url).header(ACCEPT_ENCODING, "gzip").send()?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let response = response.error_for_status()?;
    if !response.status().is_success() {
        return Ok(None);
    }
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
    if reader.take(limit + 1).read_to_string(&mut body).is_err() || body.len() as u64 > limit {
        return Ok(None);
    }
    Ok(Some(body))
}

fn patch_product(html: &str, id: &str) -> Option<String> {
    static CONTENT_ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)<strong\b[^>]*>\s*Content ID\s*</strong>\s*([A-Z0-9_-]+)\s*</li>").unwrap()
    });
    let product = CONTENT_ID.captures(html)?.get(1)?.as_str();
    (product_title_id(product) == Some(id)).then(|| product.to_owned())
}

/// This cache lives for one lookup and only serves anonymous Store HTML
/// with the same client, gzip request and response limit. Patch responses
/// and parsed title/alias decisions are deliberately outside the cache.
struct StorePages<'a> {
    client: &'a ArtworkClient,
    bodies: VecDeque<(String, Box<str>)>,
    bytes: usize,
}

impl<'a> StorePages<'a> {
    fn new(client: &'a ArtworkClient) -> Self {
        Self {
            client,
            bodies: VecDeque::new(),
            bytes: 0,
        }
    }

    fn read(&mut self, url: String) -> reqwest::Result<Option<&str>> {
        const LIMIT: usize = 8 * 1024 * 1024;
        if let Some(index) = self.bodies.iter().position(|(key, _)| *key == url) {
            return Ok(Some(&self.bodies[index].1));
        }
        let Some(body) = read_page(self.client, &url, LIMIT as u64)? else {
            return Ok(None);
        };
        while self.bodies.len() >= 8 || self.bytes + body.len() > LIMIT {
            let (_, oldest) = self.bodies.pop_front().expect("body fits the page limit");
            self.bytes -= oldest.len();
        }
        self.bytes += body.len();
        self.bodies.push_back((url, body.into_boxed_str()));
        Ok(self.bodies.back().map(|(_, body)| body.as_ref()))
    }
}

pub(super) fn fetch_for_game(
    client: &ArtworkClient,
    index: &BTreeMap<String, Pages>,
    title_ids: &BTreeSet<String>,
    platforms: &BTreeSet<String>,
    title: &str,
    aliases: &BTreeSet<String>,
) -> reqwest::Result<Option<Metadata>> {
    let name = title_key(title);
    let mut last_error = None;
    let mut store = StorePages::new(client);
    if let Some(pages) = index.get(&name) {
        match fetch_candidates(&mut store, pages, title_ids, &name) {
            Ok(Some(metadata)) => return Ok(Some(metadata)),
            Ok(None) => {}
            Err(error) if error.status() == Some(StatusCode::TOO_MANY_REQUESTS) => {
                return Err(error);
            }
            Err(error) => last_error = Some(error),
        }
    }
    let expected_title = full_title_key(title);
    let mut checked = BTreeSet::new();
    for (product, developer) in shorter_title_products(index, &name, title_ids, platforms) {
        if !checked.insert(product) {
            continue;
        }
        match store.read(format!("{STORE}/product/{product}")) {
            Ok(Some(body)) => {
                if let Some(mut metadata) = parse(body, "Product", product, [name.as_str()])
                    && metadata
                        .title
                        .as_deref()
                        .is_some_and(|title| full_title_key(title) == expected_title)
                {
                    if metadata.developer.is_none() {
                        metadata.developer = developer.map(str::to_owned);
                    }
                    return Ok(Some(metadata));
                }
            }
            Ok(None) => {}
            Err(error) if error.status() == Some(StatusCode::TOO_MANY_REQUESTS) => {
                return Err(error);
            }
            Err(error) => last_error = Some(error),
        }
    }
    // Patch indexes supply the content ID when the Atlas listing is absent.
    // Verify the SKU and title again on the official Store product page.
    for (id, host) in title_ids
        .iter()
        .filter_map(|id| Some((id, patch_host(id)?)))
    {
        let product = match read_page(client, &format!("https://{host}/{id}"), 1024 * 1024) {
            Ok(body) => body.and_then(|body| patch_product(&body, id)),
            Err(error) => {
                let throttled = error.status() == Some(StatusCode::TOO_MANY_REQUESTS);
                last_error = Some(error);
                if throttled {
                    break;
                }
                continue;
            }
        };
        let Some(product) = product else { continue };
        match store.read(format!("{STORE}/product/{product}")) {
            Ok(Some(body)) => {
                let names =
                    std::iter::once(name.as_str()).chain(aliases.iter().map(String::as_str));
                if let Some(metadata) = parse(body, "Product", &product, names) {
                    return Ok(Some(metadata));
                }
            }
            Ok(None) => {}
            Err(error) if error.status() == Some(StatusCode::TOO_MANY_REQUESTS) => {
                return Err(error);
            }
            Err(error) => last_error = Some(error),
        }
    }
    last_error.map_or(Ok(None), Err)
}

pub(super) fn fetch(
    client: &ArtworkClient,
    pages: &Pages,
    title_ids: &BTreeSet<String>,
    name: &str,
) -> reqwest::Result<Option<Metadata>> {
    fetch_candidates(&mut StorePages::new(client), pages, title_ids, name)
}

fn fetch_candidates(
    store: &mut StorePages<'_>,
    pages: &Pages,
    title_ids: &BTreeSet<String>,
    name: &str,
) -> reqwest::Result<Option<Metadata>> {
    let verified_product = pages
        .verified_product
        .filter(|art| art.title_ids.iter().any(|id| title_ids.contains(*id)))
        .map(|art| art.product_id);
    let candidates = verified_product
        .into_iter()
        .map(|id| ("product", "Product", id, name))
        .chain(
            pages
                .localized_concept
                .as_ref()
                .filter(|(concept, _)| title_ids.contains(concept.title_id))
                .map(|(concept, title)| ("concept", "Concept", concept.concept_id, title.as_str())),
        )
        .chain(
            pages
                .concepts
                .iter()
                .map(|id| ("concept", "Concept", id.as_str(), name)),
        )
        .chain(
            pages
                .products
                .iter()
                .filter(|id| {
                    Some(id.as_str()) != verified_product
                        && (title_ids.is_empty()
                            || product_title_id(id).is_some_and(|id| title_ids.contains(id)))
                })
                .map(|id| ("product", "Product", id.as_str(), name)),
        );
    let mut last_error = None;
    for (path, kind, id, expected_title) in candidates {
        let body = match store.read(format!("{STORE}/{path}/{id}")) {
            Ok(Some(body)) => body,
            Ok(None) => continue,
            Err(error) if error.status() == Some(StatusCode::TOO_MANY_REQUESTS) => {
                return Err(error);
            }
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };
        if let Some(metadata) = parse(body, kind, id, [expected_title]) {
            return Ok(Some(metadata));
        }
    }
    last_error.map_or(Ok(None), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verifies_a_local_offer_for_the_requested_concept() {
        let product = "Product:UP0182-PPSA33627_00-TOYSTORYRETROPS5";
        let cache = json!({
            "Concept:100": {"defaultProduct": {"__ref": product}},
            (product): {
                "concept": {"__ref": "Concept:100"},
                "webctas": [{"__ref": "GameCTA:offer"}]
            },
            "GameCTA:offer": {"type": "ADD_TO_CART", "price": {"currencyCode": "JPY"}}
        });
        let cta = format!(r#"<script id="fixture">{{"cache":{cache}}}</script>"#);
        let page = json!({"props": {"pageProps": {
            "locale": "ja-jp", "batarangs": {"cta": {"text": cta}}
        }}})
        .to_string()
        .replace('<', r"\u003c");
        let page = format!(r#"<script id="__NEXT_DATA__">{page}</script>"#);
        assert_eq!(
            regional_products(&page, "100", "ja-jp", "JPY"),
            Some(BTreeSet::from([
                "UP0182-PPSA33627_00-TOYSTORYRETROPS5".to_owned()
            ]))
        );
        assert_eq!(
            regional_products(&page, "100", "ja-jp", "USD"),
            Some(BTreeSet::new())
        );
        assert_eq!(regional_products(&page, "100", "en-us", "USD"), None);
    }

    #[test]
    fn storefront_punctuation_and_brand_marks_share_a_lookup_key() {
        let store = title_key("Disney•Pixar Toy Story: Retro Roundup!™");
        assert_eq!(store, title_key("Disney/Pixar Toy Story: Retro Roundup!"));
        assert_eq!(store, title_key("Disney·Pixar Toy Story Retro Roundup℠"));
        assert_ne!(store, title_key("Disney/Pixar Toy Story 2: Retro Roundup!"));
    }

    #[test]
    fn patch_content_id_must_belong_to_the_requested_title() {
        let html = r#"<li><strong class="label">Content ID</strong>
            UP1234-PPSA12345_00-EXAMPLEGAME00000
            </li>"#;
        assert_eq!(
            patch_product(html, "PPSA12345").as_deref(),
            Some("UP1234-PPSA12345_00-EXAMPLEGAME00000")
        );
        assert_eq!(patch_product(html, "PPSA54321"), None);
    }

    #[test]
    fn shorter_atlas_title_supplies_only_compatible_product_candidates() {
        let ps4 = "UP1234-CUSA12345_00-EXAMPLEGAME00000";
        let ps5 = "UP1234-PPSA12345_00-EXAMPLEGAME00000";
        let atlas = BTreeMap::from([(
            "example game".to_owned(),
            Pages {
                products: [ps4.to_owned(), ps5.to_owned()].into(),
                developer: Some("Fixture Studio".to_owned()),
                ..Pages::default()
            },
        )]);
        let platforms = ["ps4".to_owned()].into();
        let title = "example game the subtitle";
        assert_eq!(
            shorter_title_products(&atlas, title, &BTreeSet::new(), &platforms).collect::<Vec<_>>(),
            [(ps4, Some("Fixture Studio"))]
        );
        let other_id = ["CUSA54321".to_owned()].into();
        assert!(
            shorter_title_products(&atlas, title, &other_id, &platforms)
                .next()
                .is_none()
        );
        assert!(
            shorter_title_products(&atlas, "example games sequel", &BTreeSet::new(), &platforms)
                .next()
                .is_none()
        );
    }

    #[test]
    fn reads_concept_art_and_default_product_metadata() {
        let url = |file: &str| format!("https://image.api.playstation.com/{file}.png");
        let media = |role, file| json!({"role": role, "type": "IMAGE", "url": url(file)});
        let sku = "UP1234-PPSA12345_00-EXAMPLEGAME00000";
        let product_key = format!("Product:{sku}");
        let product = product_key.as_str();
        let section = |cache: Value| json!({"text": format!(r#"<script id="fixture">{{"cache":{cache}}}</script>"#)});
        let batarangs = json!({
            "background-image": section(json!({
                "Concept:100": {
                    "name": "Fixture Game",
                    "defaultProduct": {"__ref": product},
                    "personalizedMeta": {"media": [media("MASTER", "cover"), media("LOGO", "logo"), media("BACKGROUND_LAYER_ART", "background"), media("SIXTEEN_BY_NINE_BANNER", "banner")]}
                },
                (product): {"name": "Fixture Game", "concept": {"__ref": "Concept:100"}, "media": [media("MASTER", "edition-cover"), media("LOGO", "other"), media("EDITION_KEY_ART", "key-art")]}
            })),
            "media-carousel": section(json!({(product): {"media": [media("SCREENSHOT", "one"), media("SCREENSHOT", "one"), media("SCREENSHOT", "two")]}})),
            "game-title": section(json!({(product): {"starRating": {"averageRating": 4.75, "totalRatingsCount": 1240}}})),
            "content-rating": section(json!({(product): {"contentRating": {"description": "ESRB Mature 17+"}}})),
            "info": section(json!({(product): {"releaseDate": "2024-08-11T00:00:00Z", "developerName": "Fixture Studio"}})),
        });
        let data = json!({"props": {"pageProps": {"batarangs": batarangs}}})
            .to_string()
            .replace('<', r"\u003c");
        let page = format!(r#"<script id="__NEXT_DATA__" type="application/json">{data}</script>"#);
        let game = parse(&page, "Concept", "100", ["fixture game"]).unwrap();
        let with_brand_marks = page.replace("Fixture Game", "Fixture® Game™");
        assert!(parse(&with_brand_marks, "Concept", "100", ["fixture game"]).is_some());
        assert_eq!(game.icon, Some(url("cover")));
        assert_eq!(game.logo, Some(url("logo")));
        assert_eq!(game.key_art, Some(url("key-art")));
        assert_eq!(game.background, Some(url("background")));
        assert_eq!(game.previews, [url("one"), url("two")]);
        assert_eq!(game.rating, Some((4.75, 1240)));
        assert_eq!(game.developer.as_deref(), Some("Fixture Studio"));
        assert_eq!(game.maturity_label.as_deref(), Some("ESRB Mature 17+"));
        assert_eq!(game.release_date.as_deref(), Some("2024-08-11"));
        assert!(parse(&page, "Concept", "100", ["another game"]).is_none());
        let edition = parse(&page, "Product", sku, ["fixture game"]).unwrap();
        assert_eq!(edition.icon, Some(url("edition-cover")));
        assert_eq!(edition.logo, Some(url("other")));
        assert_eq!(edition.product_id.as_deref(), Some(sku));
        let collection = page.replacen("Fixture Game", "Fixture Collection", 1);
        let standalone = parse(&collection, "Product", sku, ["fixture", "fixture game"]).unwrap();
        assert_eq!(standalone.icon, Some(url("edition-cover")));
        assert_eq!(standalone.background, None);
    }
}

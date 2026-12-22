use super::{
    correct_catalogue_title, insights, is_pspkg_game, match_pspkg_entries, pruning,
    titles::{casefold, grouping_key, roman_number, slug},
};
use crate::{
    Result,
    collect::{
        InsightLookups, insight_pages::PageFetcher, insights::Snapshot, pegasus_providers,
        pspkg::PspkgEntry, staged::string as s, update::UpdateSelection,
    },
    enrichment_ids::StagedCompletions,
    io::{save_json, sha256_hex},
    qualify::{
        game_metadata::{how_long_to_beat, inherit_canonical_insights, metacritic},
        regions::{declared_regions, product_region},
    },
    schema::GamesPackage,
};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::Path,
    sync::LazyLock,
};

type Set = BTreeSet<String>;
type Data = BTreeMap<String, Value>;
fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn filled(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    }
}
fn platform(id: &str, hint: &str) -> &'static str {
    let id = id.to_ascii_uppercase();
    let hint = hint.to_ascii_lowercase();
    if id.starts_with("PPSA") {
        "ps5"
    } else if id.starts_with("CUSA") {
        "ps4"
    } else if hint.contains("ps5") {
        "ps5"
    } else if hint.contains("ps4") {
        "ps4"
    } else {
        ""
    }
}
fn opt(s: &str) -> Value {
    if s.is_empty() { Value::Null } else { s.into() }
}
fn short_hash(bytes: &[u8], n: usize) -> String {
    sha256_hex(bytes)[..n].into()
}

const VERY_HIGH_TITLE_CONFIDENCE: f64 = 95.0;
const SAME_YEAR_TITLE_CONFIDENCE: f64 = 98.0;

struct TitleMatch {
    confidence: f64,
    interior_insertion: bool,
}

// Compare normalized titles at word boundaries so partial sequel numbers and
// words cannot count as matches. An inserted phrase can have matches on both sides.
fn title_match(a: &str, b: &str) -> TitleMatch {
    let a: Vec<_> = a.split_whitespace().collect();
    let b: Vec<_> = b.split_whitespace().collect();
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let prefix = short.iter().zip(&long).take_while(|(a, b)| a == b).count();
    let suffix = short[prefix..]
        .iter()
        .rev()
        .zip(long[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let characters = |words: &[&str]| words.iter().map(|word| word.chars().count()).sum::<usize>();
    let matched = characters(&short[..prefix]) + characters(&short[short.len() - suffix..]);
    let (a_chars, b_chars) = (characters(&short), characters(&long));
    let confidence = if matched == 0 {
        0.0
    } else {
        // Full coverage of a base title can score highly inside a longer bundle.
        92.0 * matched as f64 / a_chars.min(b_chars) as f64
            + 8.0 * matched as f64 / a_chars.max(b_chars) as f64
    };
    let interior_insertion = matched >= 20
        && prefix > 0
        && suffix > 0
        && prefix + suffix == short.len()
        && short.len() < long.len()
        && long[prefix..long.len() - suffix]
            .iter()
            .all(|word| word.chars().all(char::is_alphabetic) && roman_number(word).is_none());
    TitleMatch {
        confidence,
        interior_insertion,
    }
}

// This full-game bundle has its own title ID and an explicit base game name.
fn bundled_base_title(title: &str) -> Option<&'static str> {
    let (base, expansion) = title.split_once('+')?;
    let base = grouping_key(base);
    (base == "cyberpunk 2077"
        && grouping_key(expansion) == "phantom liberty"
        && title_match(&base, &grouping_key(title)).confidence >= VERY_HIGH_TITLE_CONFIDENCE)
        .then_some("Cyberpunk 2077")
}

const FIELDS: &[(&[&str], &str)] = &[
    (&["version"], "versions"),
    (&["edition"], "editions"),
    (&["format", "contentFormat"], "formats"),
    (&["compression"], "compressions"),
    (&["assetCompression"], "assetCompressions"),
    (&["filename"], "filenames"),
    (&["region"], "regions"),
    (&["label", "name"], "labels"),
    (&["provider", "downloadSource", "sourceId"], "providers"),
    (&["category"], "categories"),
    (&["sizeBytes", "sizeEstimateBytes"], "sizeBytes"),
    (&["browserUrl"], "browserUrls"),
    (&["id"], "rawIds"),
];
#[derive(Default)]
struct Entity {
    titles: Set,
    ids: Set,
    release_title_ids: Set,
    regions: BTreeSet<&'static str>,
    platform: &'static str,
    sources: Set,
    refs: Set,
    meta: Vec<(u8, String, String, Value)>,
    options: BTreeMap<(String, String), BTreeMap<String, Vec<Value>>>,
}
fn insert_value(values: &mut Vec<Value>, v: &Value) {
    if filled(v) && !values.contains(v) {
        values.push(v.clone());
    }
}
impl Entity {
    fn add(
        &mut self,
        title: &str,
        id: &str,
        platform: &'static str,
        source: &str,
        reference: &str,
        meta: Option<&Value>,
    ) {
        static ID: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)^(?:PPSA|CUSA)[0-9]{5}$").unwrap());
        // The PS5 classic and remake share an unqualified storefront title.
        let title = if title.is_empty() {
            title
        } else if let Some(standalone) = crate::reviewed_bundles::standalone_title(id) {
            standalone
        } else {
            match id {
                "PPSA07813" => "Resident Evil 2 (1998)",
                "PPSA04288" => "Resident Evil 2 (Remake)",
                _ => title,
            }
        };
        if !title.is_empty() {
            self.titles.insert(title.trim().into());
        }
        if ID.is_match(id) {
            let id = id.to_ascii_uppercase();
            if bundled_base_title(title).is_some() {
                self.release_title_ids.insert(id.clone());
            }
            self.ids.insert(id);
        }
        if !platform.is_empty() {
            debug_assert!(self.platform.is_empty() || self.platform == platform);
            self.platform = platform;
        }
        self.sources.insert(source.into());
        self.refs.insert(reference.into());
        if let Some(row) = meta {
            self.regions.extend(declared_regions(s(row, "region")));
            self.regions.extend(product_region(s(row, "contentId")));
            if source.starts_with("pegasus-") {
                for line in s(row, "description").lines() {
                    if let Some(region) = line.trim().strip_prefix("Region:") {
                        self.regions.extend(declared_regions(region));
                    }
                }
            }
            let rank = match source {
                "orbit-games" => 0,
                "orbit-v8" | "orbit-catalog" => 1,
                "padrino-upstream" => 2,
                _ => 4,
            };
            let mut row = row.clone();
            if !title.is_empty() && s(&row, "title") != title {
                row["title"] = json!(title);
            }
            self.meta.push((rank, source.into(), reference.into(), row));
        }
    }
    fn link(&mut self, row: &Value, source: &str, reference: &str, id: &str, hint: &str) {
        self.regions.extend(declared_regions(s(row, "region")));
        self.regions.extend(product_region(s(row, "contentId")));
        let url = [s(row, "url"), s(row, "browserUrl")]
            .into_iter()
            .find(|v| !v.is_empty())
            .unwrap_or("")
            .trim();
        if url.is_empty() {
            return;
        }
        let id = if id.is_empty() { s(row, "titleId") } else { id };
        let hint = if hint.is_empty() {
            s(row, "platform")
        } else {
            hint
        };
        let fields = self
            .options
            .entry((platform(id, hint).into(), url.into()))
            .or_default();
        for (keys, dest) in FIELDS {
            if let Some(v) = keys
                .iter()
                .map(|key| &row[*key])
                .find(|v| filled(v) && (**v != 0 || keys.len() == 1))
                && (v.is_string() || v.is_number())
            {
                insert_value(fields.entry(dest.to_string()).or_default(), v);
            }
        }
        for (field, value) in [
            ("titleIds", id),
            ("sourceRefs", reference),
            ("catalogues", source),
        ] {
            if !value.is_empty() {
                insert_value(fields.entry(field.into()).or_default(), &Value::from(value));
            }
        }
    }
    fn merge(&mut self, other: Self) {
        self.titles.extend(other.titles);
        self.ids.extend(other.ids);
        self.release_title_ids.extend(other.release_title_ids);
        self.regions.extend(other.regions);
        self.platform = other.platform;
        self.sources.extend(other.sources);
        self.refs.extend(other.refs);
        self.meta.extend(other.meta);
        for (identity, fields) in other.options {
            let dest = self.options.entry(identity).or_default();
            for (k, values) in fields {
                let target = dest.entry(k).or_default();
                for v in values {
                    insert_value(target, &v);
                }
            }
        }
    }
    fn game(mut self, key: &str, atlas: &Value) -> Value {
        let bundled_base = self
            .titles
            .iter()
            .find_map(|title| bundled_base_title(title));
        self.meta.sort_by(|a, b| {
            let is_bundle = |row: &Value| {
                bundled_base.is_some() && bundled_base_title(s(row, "title")).is_some()
            };
            (is_bundle(&a.3), &a.0, &a.1, &a.2).cmp(&(is_bundle(&b.3), &b.0, &b.1, &b.2))
        });
        let mut titles: Vec<_> = self.titles.into_iter().collect();
        titles.sort_by_cached_key(|s| casefold(s));
        let title = bundled_base
            .or_else(|| {
                self.meta
                    .iter()
                    .find_map(|m| m.3["title"].as_str().filter(|s| !s.is_empty()))
            })
            .or_else(|| titles.first().map(String::as_str))
            .unwrap_or(key)
            .to_owned();
        titles.retain(|s| s != &title);
        let mut metadata = json!({});
        for field in [
            "description",
            "tagline",
            "publisher",
            "developer",
            "genre",
            "cover",
            "hero",
            "coverFallback",
            "heroFallback",
            "releaseDate",
            "artworkLayout",
            "tags",
        ] {
            if let Some(v) = self.meta.iter().map(|m| &m.3[field]).find(|v| filled(v)) {
                metadata[field] = v.clone();
            }
        }
        if metadata["coverFallback"].is_null()
            && let Some(primary) = metadata["cover"].as_str()
            && let Some(alternate) =
                self.meta
                    .iter()
                    .filter_map(|m| m.3["cover"].as_str())
                    .find(|url| {
                        url.starts_with("https://")
                            && url.split(['?', '#']).next() != primary.split(['?', '#']).next()
                    })
        {
            metadata["coverFallback"] = json!(alternate);
        }
        // Keep each provider's values and attribution together while falling back
        // independently to other records already matched to this game.
        if let Some(score) = self
            .meta
            .iter()
            .filter_map(|m| metacritic(&m.3))
            .find(|score| {
                let platform = s(score, "platform");
                !matches!(platform, "ps4" | "ps5") || platform == self.platform
            })
        {
            metadata["insights"]["metacritic"] = score.clone();
        }
        if let Some(playtime) = self.meta.iter().find_map(|m| how_long_to_beat(&m.3)) {
            metadata["insights"]["howLongToBeat"] = playtime.clone();
        }
        for (field, paths) in [
            ("description", &["/summary"][..]),
            ("cover", &["/art/cover", "/posterUrl"]),
            ("hero", &["/art/hero"]),
        ] {
            if metadata[field].is_null()
                && let Some(v) = self.meta.iter().find_map(|m| {
                    paths
                        .iter()
                        .filter_map(|p| m.3.pointer(p))
                        .find(|v| filled(v))
                })
            {
                metadata[field] = v.clone();
            }
        }
        let mut ids: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut dates = json!({});
        for id in self.ids {
            ids.entry(platform(&id, "").into())
                .or_default()
                .push(id.clone());
            if let Some(v) = atlas.get(&id).filter(|v| filled(v)).or_else(|| {
                self.meta
                    .iter()
                    .map(|m| &m.3)
                    .find(|m| (m["titleId"] == id || m["id"] == id) && filled(&m["releaseDate"]))
                    .map(|m| &m["releaseDate"])
            }) {
                dates[&id] = v.clone();
            }
        }
        let mut releases = Vec::new();
        // Keep numeric versions distinct from strings with the same spelling.
        let mut versions = BTreeMap::new();
        for ((p, url), fields) in self.options {
            let py = if p.is_empty() { "None" } else { &p };
            let rid = format!(
                "release-{}",
                short_hash(format!("{py}\0{url}").as_bytes(), 16)
            );
            let mut release = json!({"id":rid,"url":url,"platform":opt(&p)});
            for (k, mut vals) in fields {
                vals.sort_by_cached_key(|v| {
                    v.as_str().map(casefold).unwrap_or_else(|| v.to_string())
                });
                release[k] = Value::Array(vals);
            }
            if !self.release_title_ids.is_empty()
                && let [id] = list(&release["titleIds"])
                && let Some(id) = id.as_str().map(str::to_ascii_uppercase)
                && self.release_title_ids.contains(&id)
            {
                release["playStationTitleId"] = id.into();
            }
            let values = |field: &str| {
                release[field]
                    .as_array()
                    .cloned()
                    .unwrap_or_else(|| vec![Value::Null])
            };
            let order_key = |v: &Value| match v {
                Value::Null => "None".to_string(),
                Value::String(s) => s.clone(),
                _ => v.to_string(),
            };
            for id in values("titleIds") {
                for version in values("versions") {
                    let key = (
                        py.to_owned(),
                        order_key(&id),
                        order_key(&version),
                        id.to_string(),
                        version.to_string(),
                    );
                    let (_, release_ids) = versions.entry(key).or_insert_with(|| {
                        (
                            json!({"platform": opt(&p), "titleId": id, "version": version}),
                            Set::new(),
                        )
                    });
                    release_ids.insert(rid.clone());
                }
            }
            releases.push(release);
        }
        let versions: Vec<_> = versions
            .into_values()
            .map(|(mut row, ids)| {
                row["releaseIds"] = json!(ids);
                row
            })
            .collect();
        let platforms: Vec<_> = [self.platform]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect();
        json!({
            "id": slug(&title), "title": title, "aliases": titles, "platforms": platforms,
            "titleIds": ids, "metadata": metadata, "releaseDates": dates, "catalogues": self.sources,
            "releaseRegions": self.regions,
            "sourceRefs": self.refs, "versions": versions, "releases": releases
        })
    }
}

#[derive(Default)]
struct Library {
    entities: BTreeMap<String, Entity>,
    addons: Vec<(String, String, Value)>,
}
impl Library {
    fn load(data: &Data) -> Result<Self> {
        let mut lib = Self::default();
        for (i, row) in list(data.get("orbit-games").unwrap_or(&Value::Null))
            .iter()
            .enumerate()
        {
            let title_id = s(row, "titleId");
            let platform = platform(title_id, s(row, "platform"));
            let key = format!("orbit:{}:{platform}", s(row, "id"));
            let reviewed_title_id =
                crate::reviewed_bundles::standalone_title(title_id).map_or("", |_| title_id);
            lib.entities.entry(key).or_default().add(
                s(row, "title"),
                reviewed_title_id,
                platform,
                "orbit-games",
                &format!("orbit-games:{i}"),
                Some(row),
            );
        }
        for src in [
            "orbit-releases",
            "orbit-v3",
            "orbit-v4",
            "orbit-v5",
            "orbit-v6",
            "orbit-v7",
            "orbit-v8",
            "orbit-catalog",
        ] {
            let Some(doc) = data.get(src) else { continue };
            let rows = if doc.is_array() {
                doc
            } else {
                &doc["releases"]
            };
            for (i, row) in list(rows).iter().enumerate() {
                let id = s(row, "titleId");
                let key = ["gameId", "titleId", "id"]
                    .iter()
                    .map(|k| s(row, k))
                    .find(|v| !v.is_empty())
                    .ok_or("release has no identity")?;
                let platform = platform(id, s(row, "platform"));
                let e = lib
                    .entities
                    .entry(format!("orbit:{key}:{platform}"))
                    .or_default();
                let r = format!("{src}:releases:{i}");
                let title = s(row, "title");
                e.add(
                    title,
                    id,
                    platform,
                    src,
                    &r,
                    (!title.is_empty()).then_some(row),
                );
                e.link(row, src, &r, "", "");
            }
        }
        for src in ["orbit-addons", "orbit-v8", "orbit-catalog"] {
            let Some(doc) = data.get(src) else { continue };
            let rows = if doc.is_array() { doc } else { &doc["addons"] };
            for (i, row) in list(rows).iter().enumerate() {
                lib.addons
                    .push((src.into(), format!("{src}:addons:{i}"), row.clone()));
            }
        }
        let src = "padrino-upstream";
        let doc = &data[src];
        for section in ["games", "twins"] {
            for (i, row) in list(&doc[section]).iter().enumerate() {
                let id = s(row, "id");
                if !id.is_empty() {
                    lib.entities
                        .entry(format!("padrino:{id}"))
                        .or_default()
                        .add(
                            s(row, "title"),
                            id,
                            platform(id, s(row, "platform")),
                            src,
                            &format!("{src}:{section}:{i}"),
                            Some(row),
                        );
                }
            }
        }
        for section in ["pages", "releases"] {
            for (id, row) in doc[section].as_object().ok_or("invalid Padrino snapshot")? {
                let r = format!("{src}:{section}:{id}");
                let e = lib.entities.entry(format!("padrino:{id}")).or_default();
                e.add(
                    "",
                    id,
                    platform(id, ""),
                    src,
                    &r,
                    (section == "pages").then_some(row),
                );
                if section == "releases" {
                    for (i, link) in list(row).iter().enumerate() {
                        let link_id = match (id.as_str(), s(link, "id"), s(link, "titleId")) {
                            // This opaque mirror is paired with the FileKeeper package
                            // for Black Ops II in the source's PS4 release listing.
                            ("CUSA57547", "r7f9ac736481f", _) => "CUSA57548",
                            ("CUSA57547", _, "CUSA57548") => "CUSA57548",
                            ("CUSA10785", _, "CUSA10788") => "CUSA10788",
                            ("CUSA23501", _, "CUSA26615") => "CUSA26615",
                            ("CUSA23501", _, "CUSA26618") => "CUSA26618",
                            ("CUSA43932", _, "CUSA43978") => "CUSA43978",
                            ("CUSA43932", _, "CUSA43980") => "CUSA43980",
                            ("PPSA03525", "r58604ce3f334", _) => "PPSA03525",
                            ("PPSA03525", "r78b22ea539eb", _) => "PPSA03528",
                            ("PPSA03525", "r5aea56571041", _) => "PPSA03531",
                            // The remaining URLs are labeled only as Trilogy mirrors.
                            ("PPSA03525", _, "") => continue,
                            _ => id,
                        };
                        let reference = format!("{r}:{i}");
                        let target = lib
                            .entities
                            .entry(format!("padrino:{link_id}"))
                            .or_default();
                        if link_id != id {
                            target.add(
                                crate::reviewed_bundles::standalone_title(link_id).unwrap(),
                                link_id,
                                platform(link_id, ""),
                                src,
                                &reference,
                                None,
                            );
                        }
                        target.link(link, src, &reference, link_id, "");
                    }
                }
            }
        }
        for name in pegasus_providers() {
            let src = format!("pegasus-{name}");
            for (i, row) in list(&data[&src]["packages"]).iter().enumerate() {
                let r = format!("{src}:packages:{i}");
                if s(row, "category").eq_ignore_ascii_case("dlc") {
                    lib.addons.push((src.clone(), r, row.clone()));
                    continue;
                }
                let id = s(row, "titleId");
                let title = s(row, "title");
                let platform = platform(id, s(row, "platform"));
                if name == "pfs"
                    && id == "2026"
                    && platform.is_empty()
                    && title.eq_ignore_ascii_case("Avowed")
                {
                    // This row has no valid PlayStation title ID for its download.
                    continue;
                }
                if id == "PPSA28420" && grouping_key(title).starts_with("suicide squad ") {
                    // This source paired a Suicide Squad download with NBA 2K26's ID.
                    continue;
                }
                let e = lib
                    .entities
                    .entry(format!("pegasus:{name}:{i}"))
                    .or_default();
                e.add(title, id, platform, &src, &r, Some(row));
                for (j, link) in list(&row["downloadLinks"]).iter().enumerate() {
                    if name == "dlps" {
                        let label = s(link, "name");
                        let gta_trilogy = id == "PPSA03525"
                            && title.eq_ignore_ascii_case(
                                "Grand Theft Auto The Trilogy The Definitive Edition",
                            )
                            && !label.ends_with(" part 1");
                        let metal_gear_bundle = id == "PPSA14363"
                            && title
                                .eq_ignore_ascii_case("Metal Gear Solid Master Collection Vol 1")
                            && (label.ends_with(" part 3") || label.ends_with(" part 4"));
                        if gta_trilogy || metal_gear_bundle {
                            // The standalone source supplies the verified links.
                            continue;
                        }
                    }
                    let mut link = link.clone();
                    for k in ["version", "sizeBytes", "downloadSource"] {
                        link[k] = row[k].clone();
                    }
                    e.link(&link, &src, &format!("{r}:downloadLinks:{j}"), id, platform);
                }
            }
        }
        for p in ["ps4", "ps5"] {
            let src = format!("pspkg-{p}");
            for (i, row) in list(&data[&src]).iter().enumerate() {
                let title = s(row, "title");
                if !is_pspkg_game(p, title) {
                    continue;
                }
                let href = s(row, "href");
                let index = href
                    .strip_suffix(".html")
                    .and_then(|path| path.rsplit_once('-'))
                    .map_or("", |(_, id)| id);
                if crate::reviewed_bundles::contains_index(p, index) {
                    continue;
                }
                let title = match (p, index) {
                    ("ps4", "13722") => "Call of Duty: Black Ops",
                    ("ps5", "14251") => "Metal Gear Solid: Master Collection Version",
                    ("ps5", "14252") => {
                        "Metal Gear Solid 3: Snake Eater – Master Collection Version"
                    }
                    _ => title,
                };
                let reference = format!("{src}:{i}");
                let e = lib.entities.entry(format!("{src}:{href}")).or_default();
                e.add(title, "", p, &src, &reference, Some(row));
            }
        }
        Ok(lib)
    }
}
fn root(parents: &mut [usize], mut i: usize) -> usize {
    while parents[i] != i {
        parents[i] = parents[parents[i]];
        i = parents[i];
    }
    i
}

fn group_entities(entities: BTreeMap<String, Entity>) -> BTreeMap<usize, (String, Entity)> {
    let mut parent = (0..entities.len()).collect::<Vec<_>>();
    let mut owners = HashMap::new();
    for (index, e) in entities.values().enumerate() {
        let names = e
            .titles
            .iter()
            .map(|t| grouping_key(bundled_base_title(t).unwrap_or(t)))
            .filter(|t| t.chars().count() >= 3)
            .map(|t| format!("name:{t}"));
        for identity in e.ids.iter().map(|id| format!("id:{id}")).chain(names) {
            if let Some(prev) = owners.insert((e.platform, identity), index) {
                let a = root(&mut parent, prev);
                let b = root(&mut parent, index);
                parent[a.max(b)] = a.min(b);
            }
        }
    }
    // Collect date evidence after exact matches so undated provider rows can
    // inherit the year of the game they already belong to.
    let exact_roots: Vec<_> = (0..parent.len()).map(|i| root(&mut parent, i)).collect();
    let mut years = vec![BTreeSet::new(); parent.len()];
    for (index, entity) in entities.values().enumerate() {
        for (_, _, _, row) in &entity.meta {
            let year = s(row, "releaseDate").split('-').next().unwrap_or_default();
            if year.len() == 4 && year.bytes().all(|digit| digit.is_ascii_digit()) {
                years[exact_roots[index]].insert(year);
            }
        }
    }
    let mut titles_by_year_and_boundary = HashMap::<_, Vec<_>>::new();
    for ((platform, identity), &index) in &owners {
        let Some(title) = identity.strip_prefix("name:") else {
            continue;
        };
        let group = exact_roots[index];
        if years[group].len() != 1 {
            continue;
        }
        let mut words = title.split_whitespace();
        let (Some(first), Some(last)) = (words.next(), words.next_back()) else {
            continue;
        };
        let year = *years[group].first().unwrap();
        titles_by_year_and_boundary
            .entry((platform, year, first, last))
            .or_default()
            .push((group, title));
    }
    let mut candidates = vec![BTreeSet::new(); parent.len()];
    for titles in titles_by_year_and_boundary.values() {
        for (offset, &(group, title)) in titles.iter().enumerate() {
            for &(other, other_title) in &titles[..offset] {
                if group == other {
                    continue;
                }
                let matched = title_match(title, other_title);
                if matched.interior_insertion && matched.confidence >= SAME_YEAR_TITLE_CONFIDENCE {
                    candidates[group].insert(other);
                    candidates[other].insert(group);
                }
            }
        }
    }
    // Require an unambiguous pairing before joining distinct title groups.
    let mut edition_groups = BTreeSet::new();
    for (group, matches) in candidates.iter().enumerate() {
        if matches.len() == 1
            && let Some(&other) = matches.first()
            && group < other
            && candidates[other].len() == 1
        {
            edition_groups.extend([group, other]);
            parent[other] = group;
        }
    }

    let mut groups: BTreeMap<usize, (String, Entity)> = BTreeMap::new();
    for (index, (key, mut e)) in entities.into_iter().enumerate() {
        if edition_groups.contains(&exact_roots[index]) {
            e.release_title_ids.extend(e.ids.iter().cloned());
        }
        groups
            .entry(root(&mut parent, index))
            .or_insert_with(|| (key, Entity::default()))
            .1
            .merge(e);
    }
    groups
}

fn variant_id(id: &str, game: &Value) -> Result<String> {
    let mut bytes = serde_json::to_vec(&game["titleIds"])?;
    bytes.push(b'\n');
    Ok(format!("{id}-{}", short_hash(&bytes, 8)))
}

fn assign_game_ids(games: &mut [Value]) -> Result<Set> {
    let reserved: Set = games.iter().map(|game| s(game, "id").to_owned()).collect();
    let ps5_ids: Set = games
        .iter()
        .filter(|game| game["platforms"][0] == "ps5")
        .map(|game| s(game, "id").to_owned())
        .collect();
    let mut used = Set::new();
    let mut renamed = Vec::new();
    for (index, game) in games.iter_mut().enumerate() {
        let mut id = s(game, "id").to_owned();
        let needs_platform_suffix = game["platforms"][0] == "ps4" && ps5_ids.contains(&id);
        if needs_platform_suffix {
            id.push_str("-ps4");
        }
        if used.contains(&id) || (needs_platform_suffix && reserved.contains(&id)) {
            id = variant_id(&id, game)?;
        }
        if !used.insert(id.clone()) {
            return Err(format!("ambiguous game output ID {id}").into());
        }
        game["id"] = id.into();

        let original = s(game, "title").to_owned();
        correct_catalogue_title(game);
        let corrected = s(game, "title");
        let original_base = slug(&original);
        let translated = original.chars().any(|ch| {
            matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}')
        });
        let mut base = slug(corrected);
        if base == "untitled" && !corrected.eq_ignore_ascii_case("untitled") {
            if let Some(id) = game["titleIds"]
                .as_object()
                .into_iter()
                .flat_map(|platforms| platforms.values())
                .flat_map(list)
                .find_map(Value::as_str)
            {
                base = id.to_ascii_lowercase();
            }
        }
        if base != original_base && (translated || original_base == "untitled") {
            renamed.push((index, base));
        }
    }

    let mut ps5_ids = ps5_ids;
    ps5_ids.extend(
        renamed
            .iter()
            .filter(|(index, _)| games[*index]["platforms"][0] == "ps5")
            .map(|(_, base)| base.clone()),
    );
    let reserved: Set = renamed.iter().map(|(_, base)| base.clone()).collect();
    // Reserve old IDs while assigning replacements so no other game takes one.
    for (index, mut id) in renamed {
        let game = &mut games[index];
        let legacy = s(game, "id").to_owned();
        let needs_platform_suffix = game["platforms"][0] == "ps4" && ps5_ids.contains(&id);
        if needs_platform_suffix {
            id.push_str("-ps4");
        }
        if id == legacy {
            continue;
        }
        if used.contains(&id) || (needs_platform_suffix && reserved.contains(&id)) {
            id = variant_id(&id, game)?;
        }
        if !used.insert(id.clone()) {
            return Err(format!("ambiguous game output ID {id}").into());
        }
        game["id"] = id.into();
        game["legacyIds"] = json!([legacy]);
    }
    for game in games {
        for id in list(&game["legacyIds"]).iter().filter_map(Value::as_str) {
            used.remove(id);
        }
    }
    Ok(used)
}

pub(super) fn build(
    dir: &Path,
    data: &Data,
    pspkg_entries: Vec<PspkgEntry>,
    snapshots: &[Snapshot],
    feeds: &[Snapshot],
    archived: Option<&GamesPackage>,
    cached_pages: &Path,
    lookups: Option<(&InsightLookups, &mut PageFetcher)>,
    update: Option<&UpdateSelection>,
) -> Result<(Value, StagedCompletions)> {
    let track_completions = lookups
        .as_ref()
        .is_some_and(|(settings, _)| settings.game_order_path.is_some());
    let Library { entities, addons } = Library::load(data)?;
    let mut games = group_entities(entities)
        .into_values()
        .map(|(key, e)| e.game(&key, &data["atlas-dates"]))
        .collect::<Vec<_>>();
    games.sort_by_cached_key(|g| (casefold(s(g, "title")), s(g, "id").to_owned()));
    let mut used = assign_game_ids(&mut games)?;
    let excluded = crate::reviewed_bundles::game_ids();
    let mut excluded_refs = BTreeSet::new();
    games.retain(|game| {
        let id = s(game, "id");
        if !excluded.contains(id) {
            return true;
        }
        used.remove(id);
        excluded_refs.extend(
            list(&game["sourceRefs"])
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        false
    });
    let mut pspkg_entries = pspkg_entries;
    pspkg_entries.retain(|entry| {
        !crate::reviewed_bundles::contains_index(&entry.platform, &entry.index_id)
            && !excluded_refs.contains(&format!("pspkg-{}:{}", entry.platform, entry.ordinal))
    });
    let mut by_orbit = HashMap::new();
    let mut by_tid = HashMap::new();
    let mut by_title: HashMap<_, Set> = HashMap::new();
    for game in &mut games {
        let game_platform = platform("", game["platforms"][0].as_str().unwrap_or(""));
        let id = s(game, "id").to_owned();
        insights::clear_mismatched_provider_records(game);
        for reference in list(&game["sourceRefs"]).iter().filter_map(Value::as_str) {
            if let Some(index) = reference.strip_prefix("orbit-games:") {
                by_orbit.insert(
                    (
                        s(&data["orbit-games"][index.parse::<usize>()?], "id"),
                        game_platform,
                    ),
                    id.clone(),
                );
            }
        }
        for platform in ["ps4", "ps5"] {
            for tid in list(&game["titleIds"][platform])
                .iter()
                .filter_map(Value::as_str)
            {
                by_tid.insert(tid.to_owned(), id.clone());
            }
        }
        for name in std::iter::once(s(game, "title"))
            .chain(list(&game["aliases"]).iter().filter_map(Value::as_str))
        {
            by_title
                .entry((grouping_key(name), game_platform))
                .or_default()
                .insert(id.clone());
        }
    }
    let (
        [scores_added, playtimes_added],
        [scores_from_feeds, playtimes_from_feeds],
        [scores_from_pages, playtimes_from_pages],
        [scores_from_archive, playtimes_from_archive],
        [scores_from_cache, playtimes_from_cache],
    ) = if snapshots.is_empty()
        && feeds.is_empty()
        && lookups.is_none()
        && archived.is_none()
        && !cached_pages.is_dir()
    {
        ([0, 0], [0, 0], [0, 0], [0, 0], [0, 0])
    } else {
        let (canonical, indexes, _) = match_pspkg_entries(pspkg_entries, &games)?;
        inherit_canonical_insights(&mut games, &canonical)?;
        let pinned = insights::apply(&mut games, &canonical, snapshots.iter());
        let fetched = if feeds.is_empty() {
            [0, 0]
        } else {
            // Keep earlier evidence about conflicting matches in the gap-fill pass.
            insights::apply(&mut games, &canonical, snapshots.iter().chain(feeds))
        };
        let carried = archived
            .map(|package| insights::restore_packaged(&mut games, &canonical, package))
            .unwrap_or([0, 0]);
        let (cached, _) = insights::apply_cached_pages(&mut games, &canonical, cached_pages)?;
        let pages = match lookups {
            Some((settings, fetcher)) => {
                let mut settings = settings.clone();
                if let Some(update) = update
                    && settings.game_order_path.is_none()
                {
                    let archived = archived.ok_or("update requires an existing games archive")?;
                    let prior_ids: BTreeSet<_> = archived
                        .games
                        .iter()
                        .map(|game| game.orbit_id.as_str())
                        .collect();
                    let owner_ids =
                        crate::published::owner_ids(&games, &canonical, &indexes, archived);
                    let mut selected = Set::new();
                    for (game, &owner) in games.iter().zip(&canonical) {
                        let pspkg = list(&game["sourceRefs"])
                            .iter()
                            .filter_map(Value::as_str)
                            .any(|reference| {
                                reference.starts_with("pspkg-") && update.contains(reference)
                            });
                        if pspkg
                            || list(&game["releases"])
                                .iter()
                                .any(|row| update.matches(row))
                        {
                            if !prior_ids.contains(owner_ids[owner].as_str()) {
                                selected.insert(s(&games[owner], "id").to_owned());
                            }
                        }
                    }
                    settings.update_game_ids = Some(selected);
                }
                insights::lookup_missing(
                    &mut games,
                    &canonical,
                    snapshots.iter().chain(feeds),
                    &settings,
                    fetcher,
                    dir,
                )?
            }
            None => [0, 0],
        };
        (pinned, fetched, pages, carried, cached)
    };
    let mut records = BTreeMap::new();
    for (src, reference, mut row) in addons {
        if let Some(update) = update {
            if !update.contains(&reference) {
                continue;
            }
            if src.starts_with("pegasus-")
                && let Some(links) = row["downloadLinks"].as_array_mut()
            {
                let mut ordinal = 0;
                links.retain(|_| {
                    let eligible = update.contains(&format!("{reference}:downloadLinks:{ordinal}"));
                    ordinal += 1;
                    eligible
                });
            }
        }
        let id = if src.starts_with("pegasus-") {
            format!(
                "addon-{}",
                short_hash(
                    format!(
                        "{src}\0{}\0{}",
                        row["titleId"].as_str().unwrap_or("None"),
                        row["title"].as_str().unwrap_or("None")
                    )
                    .as_bytes(),
                    16
                )
            )
        } else {
            [s(&row, "addonId"), s(&row, "id")]
                .into_iter()
                .find(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("addon-{}", short_hash(reference.as_bytes(), 16)))
        };
        if Path::new(&id).file_name().and_then(|v| v.to_str()) != Some(&id) {
            return Err(format!("invalid add-on ID {id}").into());
        }
        let addon = records.entry(id.clone()).or_insert_with(|| {
            json!({
                "id": id, "title": row["title"], "titleId": row["titleId"],
                "baseGameId": null, "sourceRefs": [], "catalogues": []
            })
        });
        let title = s(&row, "title");
        let title_id = s(&row, "titleId");
        let addon_platform = platform(title_id, s(&row, "platform"));
        let base = by_orbit
            .get(&(s(&row, "baseGameId"), addon_platform))
            .or_else(|| by_tid.get(&title_id.to_ascii_uppercase()))
            .or_else(|| {
                if !title.to_ascii_lowercase().ends_with("(dlc)") {
                    return None;
                }
                let name = grouping_key(title[..title.len() - 5].trim_end());
                let matches = by_title.get(&(name, addon_platform))?;
                if matches.len() == 1 {
                    matches.first()
                } else {
                    None
                }
            });
        if let Some(base) = base {
            addon["baseGameId"] = base.clone().into();
        }
        for (k, v) in [("sourceRefs", reference), ("catalogues", src)] {
            insert_value(addon[k].as_array_mut().unwrap(), &v.into());
        }
        if let Some(v) = ["releases", "downloadLinks"]
            .iter()
            .map(|k| &row[*k])
            .find(|v| filled(v))
        {
            addon["releases"] = v.clone();
        }
        for k in [
            "description",
            "contents",
            "requirements",
            "type",
            "addonType",
        ] {
            if filled(&row[k]) {
                addon[k] = row[k].clone();
            }
        }
        if !addon_platform.is_empty() {
            addon["platform"] = addon_platform.into();
        }
    }
    let addons_dir = dir.join("addons");
    fs::create_dir_all(&addons_dir)?;
    let mut attached: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, addon) in &records {
        save_json(&addons_dir.join(format!("{id}.json")), addon)?;
        if let Some(base) = addon["baseGameId"].as_str() {
            attached.entry(base.into()).or_default().push(id.clone());
        }
    }
    pruning(&addons_dir, &records.keys().cloned().collect())?;
    let mut releases = 0;
    let mut versions = 0;
    let mut completed = StagedCompletions::default();
    for g in &mut games {
        let id = s(g, "id").to_string();
        g["addons"] = json!(attached.remove(&id).unwrap_or_default());
        releases += list(&g["releases"]).len();
        versions += list(&g["versions"]).len();
        if track_completions {
            completed.save_game(dir, id, g)?;
        } else {
            save_json(&dir.join(format!("{id}.json")), g)?;
        }
    }
    used.insert("manifest".into());
    pruning(dir, &used)?;
    let counts = json!({
        "games": games.len(), "releases": releases, "versionGroups": versions,
        "addons": records.len(), "collections": 0, "gamesInCollections": 0,
        "metacriticScoresAdded": scores_added + scores_from_feeds + scores_from_archive + scores_from_cache + scores_from_pages,
        "howLongToBeatRecordsAdded": playtimes_added + playtimes_from_feeds + playtimes_from_archive + playtimes_from_cache + playtimes_from_pages,
        "metacriticScoresFromArchive": scores_from_archive,
        "howLongToBeatRecordsFromArchive": playtimes_from_archive,
        "metacriticScoresFromCache": scores_from_cache,
        "howLongToBeatRecordsFromCache": playtimes_from_cache,
        "metacriticScoresFromFeeds": scores_from_feeds,
        "howLongToBeatRecordsFromFeeds": playtimes_from_feeds,
        "metacriticScoresFromLookups": scores_from_pages,
        "howLongToBeatRecordsFromLookups": playtimes_from_pages
    });
    Ok((counts, completed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localized_games_use_corrected_ids_and_keep_the_previous_ids() {
        let mut games = vec![
            json!({
                "id": "untitled",
                "title": "飛翔鮫！鮫！鮫！",
                "platforms": ["ps4"],
                "titleIds": {"ps4": ["CUSA29482"]}
            }),
            json!({
                "id": "untitled-goose-game",
                "title": "Untitled Goose Game",
                "platforms": ["ps4"],
                "titleIds": {"ps4": ["CUSA23081"]}
            }),
        ];
        let used = assign_game_ids(&mut games).unwrap();
        assert_eq!(games[0]["id"], "flying-fire-shark");
        assert_eq!(games[0]["legacyIds"], json!(["untitled"]));
        assert!(!used.contains("untitled"));
        assert_eq!(games[1]["id"], "untitled-goose-game");
        assert!(games[1]["legacyIds"].is_null());
    }

    #[test]
    fn resident_evil_2_storefront_title_keeps_classic_and_remake_separate() {
        let entities = [
            ("PPSA07813", "Resident Evil 2 (1998)"),
            ("PPSA04288", "Resident Evil 2 (Remake)"),
        ]
        .into_iter()
        .map(|(id, _)| {
            let mut entity = Entity::default();
            entity.add(
                "RESIDENT EVIL 2",
                id,
                "ps5",
                "padrino-upstream",
                id,
                Some(&json!({"title": "RESIDENT EVIL 2"})),
            );
            (id.to_owned(), entity)
        })
        .collect();
        let games: BTreeMap<_, _> = group_entities(entities)
            .into_values()
            .map(|(key, entity)| (key.clone(), entity.game(&key, &Value::Null)))
            .collect();
        assert_eq!(games.len(), 2);
        assert_eq!(games["PPSA07813"]["title"], "Resident Evil 2 (1998)");
        assert_eq!(games["PPSA04288"]["title"], "Resident Evil 2 (Remake)");
    }

    #[test]
    fn shared_orbit_game_id_keeps_releases_on_their_own_platform() {
        let mut data = [
            "orbit-games",
            "orbit-releases",
            "orbit-addons",
            "orbit-v3",
            "orbit-v4",
            "orbit-v5",
            "orbit-v6",
            "orbit-v7",
            "orbit-v8",
            "orbit-catalog",
            "pspkg-ps4",
            "pspkg-ps5",
        ]
        .into_iter()
        .map(|source| (source.to_owned(), Value::Null))
        .collect::<Data>();
        data.insert(
            "padrino-upstream".into(),
            json!({"pages": {}, "releases": {}}),
        );
        for provider in pegasus_providers() {
            data.insert(format!("pegasus-{provider}"), Value::Null);
        }
        data.insert("orbit-games".into(), json!([
            {"id": "shared", "title": "Example Game", "platform": "ps4", "releaseDate": "2020-01-01"},
            {"id": "shared", "title": "Example Game", "platform": "ps5", "releaseDate": "2022-01-01"}
        ]));
        data.insert(
            "orbit-releases".into(),
            json!([
                {"gameId": "shared", "titleId": "CUSA00001", "url": "https://example.test/ps4"},
                {"gameId": "shared", "titleId": "PPSA00001", "url": "https://example.test/ps5"}
            ]),
        );
        data.insert("orbit-v8".into(), json!({
            "releases": [{"gameId": "shared", "titleId": "PPSA00002", "url": "https://example.test/ps5-eu"}]
        }));

        let library = Library::load(&data).unwrap();
        let games: Vec<_> = group_entities(library.entities)
            .into_values()
            .map(|(key, entity)| entity.game(&key, &Value::Null))
            .collect();
        assert_eq!(games.len(), 2);
        assert_eq!(games[0]["platforms"], json!(["ps4"]));
        assert_eq!(games[0]["titleIds"], json!({"ps4": ["CUSA00001"]}));
        assert_eq!(games[0]["releases"][0]["url"], "https://example.test/ps4");
        assert_eq!(games[0]["metadata"]["releaseDate"], "2020-01-01");
        assert_eq!(games[1]["platforms"], json!(["ps5"]));
        assert_eq!(
            games[1]["titleIds"],
            json!({"ps5": ["PPSA00001", "PPSA00002"]})
        );
        assert_eq!(games[1]["releases"].as_array().unwrap().len(), 2);
        assert_eq!(games[1]["metadata"]["releaseDate"], "2022-01-01");
    }

    #[test]
    fn touhou_classic_variants_require_a_shared_release_year() {
        let classic = "Touhou Koumakyou: Classic - the Embodiment of Scarlet Devil";
        let new_classic = "Touhou Koumakyou: New Classic - the Embodiment of Scarlet Devil";
        let similar = "Touhou Koumakyou: New Classic - the Embodiment of Crimson Devil";
        let matched = title_match(&grouping_key(classic), &grouping_key(new_classic));
        assert!(matched.confidence >= SAME_YEAR_TITLE_CONFIDENCE);
        for (variant, date, expected_groups) in [
            (new_classic, "2026-12-01", 2),
            (new_classic, "2027-09-09", 3),
            (new_classic, "", 3),
            (
                "Touhou Koumakyou: Updated Classic - the Embodiment of Scarlet Devil",
                "2026-09-09",
                2,
            ),
            (
                "Touhou Koumakyou: II Classic - the Embodiment of Scarlet Devil",
                "2026-09-09",
                3,
            ),
        ] {
            let mut entities = BTreeMap::new();
            for (title, id, date) in [
                (classic, "PPSA38505", "2026-09-09"),
                (variant, "PPSA38353", date),
                (similar, "PPSA39999", "2026-09-09"),
            ] {
                let row = json!({
                    "title": title, "titleId": id, "releaseDate": date,
                    "url": format!("https://example.test/{id}")
                });
                let mut entity = Entity::default();
                entity.add(title, id, "ps5", "orbit-releases", id, Some(&row));
                entity.link(&row, "orbit-releases", id, id, "ps5");
                entities.insert(title.to_owned(), entity);
            }
            let groups = group_entities(entities);
            assert_eq!(groups.len(), expected_groups);
            let (key, entity) = groups
                .into_values()
                .find(|(key, _)| key == classic)
                .unwrap();
            let game = entity.game(&key, &Value::Null);
            if expected_groups == 2 {
                let names: BTreeSet<_> = std::iter::once(s(&game, "title"))
                    .chain(list(&game["aliases"]).iter().filter_map(Value::as_str))
                    .collect();
                assert_eq!(names, BTreeSet::from([classic, variant]));
                assert_eq!(game["titleIds"]["ps5"], json!(["PPSA38353", "PPSA38505"]));
                let release_ids: BTreeSet<_> = list(&game["releases"])
                    .iter()
                    .map(|release| s(release, "playStationTitleId"))
                    .collect();
                assert_eq!(release_ids, BTreeSet::from(["PPSA38353", "PPSA38505"]));
            }
        }
    }

    #[test]
    fn cyberpunk_bundle_stays_with_the_ps5_base_game() {
        let base = "Cyberpunk 2077";
        let bundle = "Cyberpunk 2077 + Phantom Liberty";
        let matched = title_match(&grouping_key(base), &grouping_key(bundle));
        assert!(matched.confidence >= VERY_HIGH_TITLE_CONFIDENCE);
        assert_eq!(bundled_base_title(bundle), Some(base));
        assert_eq!(
            bundled_base_title("cyberpunk 2077 + Phantom Liberty (PS5)"),
            Some(base)
        );
        assert_eq!(bundled_base_title("Cyberpunk 2077: Phantom Liberty"), None);
        assert_eq!(bundled_base_title("Phantom Liberty"), None);
        assert_eq!(bundled_base_title("Cyberpunk 2077 + Unknown"), None);

        let mut game = Entity::default();
        let mut ps5_game = Entity::default();
        let mut edition = Entity::default();
        for (entity, title, platform, id, path, date) in [
            (&mut game, base, "ps4", "CUSA16596", "ps4", "2020-12-10"),
            (&mut ps5_game, base, "ps5", "PPSA03974", "ps5", "2022-02-15"),
            (
                &mut edition,
                bundle,
                "ps5",
                "PPSA04027",
                "bundle",
                "2023-09-26",
            ),
        ] {
            let row = json!({"title": title, "releaseDate": date, "url": format!("https://example.test/{path}")});
            entity.add(title, id, platform, "orbit-games", path, Some(&row));
            entity.link(&row, "fixture", path, id, platform);
        }
        let groups = group_entities(BTreeMap::from([
            ("ps4".into(), game),
            ("ps5".into(), ps5_game),
            (bundle.into(), edition),
        ]));
        let mut games = groups
            .into_values()
            .map(|(key, game)| game.game(&key, &Value::Null))
            .collect::<Vec<_>>();
        assert_eq!(games.len(), 2);
        games.sort_by_key(|game| game["platforms"][0].as_str().unwrap().to_owned());
        let [ps4, game] = games.as_slice() else {
            unreachable!()
        };
        assert_eq!(ps4["titleIds"], json!({"ps4": ["CUSA16596"]}));
        assert_eq!(ps4["metadata"]["releaseDate"], "2020-12-10");
        assert_eq!(ps4["releases"].as_array().unwrap().len(), 1);
        assert_eq!(ps4["releases"][0]["platform"], "ps4");
        assert!(ps4["releases"][0].get("playStationTitleId").is_none());
        assert_eq!(game["id"], "cyberpunk-2077");
        assert_eq!(game["title"], base);
        assert_eq!(game["aliases"], json!([bundle]));
        assert_eq!(game["metadata"]["releaseDate"], "2022-02-15");
        assert_eq!(game["titleIds"], json!({"ps5": ["PPSA03974", "PPSA04027"]}));
        assert_eq!(game["releases"].as_array().unwrap().len(), 2);
        assert_eq!(game["releases"][0]["platform"], "ps5");
        assert_eq!(game["releases"][0]["playStationTitleId"], "PPSA04027");
        assert_eq!(game["releases"][0]["url"], "https://example.test/bundle");
    }

    #[test]
    fn black_ops_provider_listing_keeps_the_individual_ps4_releases() {
        let mut data = Data::new();
        for source in [
            "orbit-games",
            "orbit-v3",
            "orbit-v4",
            "orbit-v5",
            "orbit-v6",
            "orbit-v7",
            "orbit-v8",
            "orbit-releases",
            "orbit-addons",
            "orbit-catalog",
            "pspkg-ps4",
            "pspkg-ps5",
        ] {
            data.insert(source.into(), json!([]));
        }
        for provider in pegasus_providers() {
            data.insert(format!("pegasus-{provider}"), json!({"packages": []}));
        }
        data.insert(
            "padrino-upstream".into(),
            json!({
                "games": [{
                    "id": "CUSA57547",
                    "title": "Call of Duty Black Ops I & II",
                    "platform": "ps4"
                }],
                "pages": {},
                "releases": {"CUSA57547": [
                    {"url": "https://example.test/first"},
                    {"url": "https://example.test/second", "titleId": "CUSA57548"},
                    {"url": "https://example.test/mirror", "id": "r7f9ac736481f"}
                ]}
            }),
        );
        let Library { entities, .. } = Library::load(&data).unwrap();
        let mut games: Vec<_> = group_entities(entities)
            .into_values()
            .map(|(key, entity)| entity.game(&key, &Value::Null))
            .collect();
        games.sort_by(|a, b| s(a, "title").cmp(s(b, "title")));
        let [first, second] = games.as_slice() else {
            panic!("expected a game for each PS4 package");
        };
        assert_eq!(first["id"], "call-of-duty-black-ops");
        assert_eq!(first["titleIds"]["ps4"], json!(["CUSA57547"]));
        assert_eq!(first["releases"][0]["url"], "https://example.test/first");
        assert_eq!(second["id"], "call-of-duty-black-ops-ii");
        assert_eq!(second["titleIds"]["ps4"], json!(["CUSA57548"]));
        assert_eq!(
            list(&second["releases"])
                .iter()
                .map(|row| s(row, "url"))
                .collect::<Vec<_>>(),
            ["https://example.test/mirror", "https://example.test/second"]
        );
    }

    #[test]
    fn version_groups_preserve_json_types_and_missing_versions() {
        let mut entity = Entity::default();
        for (index, version) in [Value::Null, json!("None"), json!(1), json!("1")]
            .into_iter()
            .enumerate()
        {
            entity.link(
                &json!({"url": format!("https://example.test/{index}"), "version": version}),
                "fixture",
                "fixture",
                "",
                "",
            );
        }
        let game = entity.game("fixture", &Value::Null);
        let versions: Vec<_> = game["versions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| &row["version"])
            .collect();
        assert_eq!(versions.len(), 4);
        for v in [json!(null), json!("None"), json!(1), json!("1")] {
            assert!(versions.contains(&&v));
        }
    }
}

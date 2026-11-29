use super::{Result, casefold, norm, pruning, save_json, slug};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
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
fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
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
fn platform(id: &str, hint: &str) -> String {
    let id = id.to_ascii_uppercase();
    let hint = hint.to_ascii_lowercase();
    let value = if id.starts_with("PPSA") {
        "ps5"
    } else if id.starts_with("CUSA") {
        "ps4"
    } else if hint.contains("ps5") {
        "ps5"
    } else if hint.contains("ps4") {
        "ps4"
    } else {
        ""
    };
    value.into()
}
fn opt(s: &str) -> Value {
    if s.is_empty() { Value::Null } else { s.into() }
}
fn short_hash(bytes: &[u8], n: usize) -> String {
    format!("{:x}", Sha256::digest(bytes))[..n].into()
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
    platforms: Set,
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
        platform: &str,
        source: &str,
        reference: &str,
        meta: Option<&Value>,
    ) {
        static ID: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)^(?:PPSA|CUSA)[0-9]{5}$").unwrap());
        if !title.is_empty() {
            self.titles.insert(title.trim().into());
        }
        if ID.is_match(id) {
            self.ids.insert(id.to_uppercase());
        }
        if !platform.is_empty() {
            self.platforms.insert(platform.into());
        }
        self.sources.insert(source.into());
        self.refs.insert(reference.into());
        if let Some(row) = meta {
            let rank = match source {
                "orbit-games" => 0,
                "orbit-v8" | "orbit-catalog" => 1,
                "padrino-upstream" => 2,
                _ => 4,
            };
            self.meta
                .push((rank, source.into(), reference.into(), row.clone()));
        }
    }
    fn link(&mut self, row: &Value, source: &str, reference: &str, id: &str, hint: &str) {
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
            .entry((platform(id, hint), url.into()))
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
        self.platforms.extend(other.platforms);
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
        self.meta
            .sort_by(|a, b| (&a.0, &a.1, &a.2).cmp(&(&b.0, &b.1, &b.2)));
        let mut titles: Vec<_> = self.titles.into_iter().collect();
        titles.sort_by_cached_key(|s| casefold(s));
        let title = self
            .meta
            .iter()
            .find_map(|m| m.3["title"].as_str().filter(|s| !s.is_empty()))
            .or_else(|| titles.first().map(String::as_str))
            .unwrap_or(key)
            .to_owned();
        titles.retain(|s| s != &title);
        let mut metadata = json!({});
        for field in [
            "description",
            "tagline",
            "publisher",
            "genre",
            "cover",
            "hero",
            "coverFallback",
            "heroFallback",
            "releaseDate",
            "artworkLayout",
            "insights",
            "tags",
        ] {
            if let Some(v) = self.meta.iter().map(|m| &m.3[field]).find(|v| filled(v)) {
                metadata[field] = v.clone();
            }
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
            ids.entry(platform(&id, "")).or_default().push(id.clone());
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
        json!({
            "id": slug(&title), "title": title, "aliases": titles, "platforms": self.platforms,
            "titleIds": ids, "metadata": metadata, "releaseDates": dates, "catalogues": self.sources,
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
    fn load(data: &Data, providers: &[(&str, &str)]) -> Result<Self> {
        let mut lib = Self::default();
        for (i, row) in list(&data["orbit-games"]).iter().enumerate() {
            let key = format!("orbit:{}", s(row, "id"));
            lib.entities.entry(key).or_default().add(
                s(row, "title"),
                "",
                s(row, "platform"),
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
            let doc = &data[src];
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
                let e = lib.entities.entry(format!("orbit:{key}")).or_default();
                let r = format!("{src}:releases:{i}");
                let title = s(row, "title");
                e.add(
                    title,
                    id,
                    &platform(id, s(row, "platform")),
                    src,
                    &r,
                    (!title.is_empty()).then_some(row),
                );
                e.link(row, src, &r, "", "");
            }
        }
        for src in ["orbit-addons", "orbit-v8", "orbit-catalog"] {
            let doc = &data[src];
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
                            s(row, "platform"),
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
                    &platform(id, ""),
                    src,
                    &r,
                    (section == "pages").then_some(row),
                );
                if section == "releases" {
                    for (i, link) in list(row).iter().enumerate() {
                        e.link(link, src, &format!("{r}:{i}"), id, "");
                    }
                }
            }
        }
        for &(name, _) in providers {
            let src = format!("pegasus-{name}");
            for (i, row) in list(&data[&src]["packages"]).iter().enumerate() {
                let r = format!("{src}:packages:{i}");
                if s(row, "category").eq_ignore_ascii_case("dlc") {
                    lib.addons.push((src.clone(), r, row.clone()));
                    continue;
                }
                let e = lib
                    .entities
                    .entry(format!("pegasus:{name}:{i}"))
                    .or_default();
                let id = s(row, "titleId");
                e.add(
                    s(row, "title"),
                    id,
                    &platform(id, s(row, "platform")),
                    &src,
                    &r,
                    Some(row),
                );
                for (j, link) in list(&row["downloadLinks"]).iter().enumerate() {
                    let mut link = link.clone();
                    for k in ["version", "sizeBytes", "downloadSource"] {
                        link[k] = row[k].clone();
                    }
                    e.link(&link, &src, &format!("{r}:downloadLinks:{j}"), id, "");
                }
            }
        }
        for p in ["ps4", "ps5"] {
            let src = format!("pspkg-{p}");
            for (i, row) in list(&data[&src]).iter().enumerate() {
                let href = s(row, "href");
                let reference = format!("{src}:{i}");
                let e = lib.entities.entry(format!("{src}:{href}")).or_default();
                e.add(s(row, "title"), "", p, &src, &reference, Some(row));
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

pub(super) fn build(dir: &Path, data: &Data, providers: &[(&str, &str)]) -> Result<Value> {
    let Library { entities, addons } = Library::load(data, providers)?;
    let mut parent = (0..entities.len()).collect::<Vec<_>>();
    let mut owners = HashMap::new();
    for (index, e) in entities.values().enumerate() {
        let names = e
            .titles
            .iter()
            .map(|t| norm(t))
            .filter(|t| t.chars().count() >= 3)
            .map(|t| format!("name:{t}"));
        for identity in e.ids.iter().map(|id| format!("id:{id}")).chain(names) {
            if let Some(prev) = owners.insert(identity, index) {
                let a = root(&mut parent, prev);
                let b = root(&mut parent, index);
                parent[a.max(b)] = a.min(b);
            }
        }
    }
    let mut groups: BTreeMap<usize, (String, Entity)> = BTreeMap::new();
    for (index, (key, e)) in entities.into_iter().enumerate() {
        groups
            .entry(root(&mut parent, index))
            .or_insert_with(|| (key, Entity::default()))
            .1
            .merge(e);
    }
    let mut games = groups
        .into_values()
        .map(|(key, e)| e.game(&key, &data["atlas-dates"]))
        .collect::<Vec<_>>();
    games.sort_by_cached_key(|g| (casefold(s(g, "title")), s(g, "id").to_owned()));
    let mut used = Set::new();
    let mut by_orbit = HashMap::new();
    let mut by_tid = HashMap::new();
    let mut by_title: HashMap<String, Set> = HashMap::new();
    for game in &mut games {
        let mut id = s(game, "id").to_string();
        if used.contains(&id) {
            let mut bytes = serde_json::to_vec(&game["titleIds"])?;
            bytes.push(b'\n');
            id = format!("{id}-{}", short_hash(&bytes, 8));
            game["id"] = id.clone().into();
        }
        if !used.insert(id.clone()) {
            return Err(format!("ambiguous game output ID {id}").into());
        }
        for reference in list(&game["sourceRefs"]).iter().filter_map(Value::as_str) {
            if let Some(index) = reference.strip_prefix("orbit-games:") {
                by_orbit.insert(
                    s(&data["orbit-games"][index.parse::<usize>()?], "id").to_string(),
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
            by_title.entry(norm(name)).or_default().insert(id.clone());
        }
    }
    let mut records = BTreeMap::new();
    for (src, reference, row) in addons {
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
        let base = by_orbit
            .get(s(&row, "baseGameId"))
            .or_else(|| by_tid.get(s(&row, "titleId")))
            .or_else(|| {
                if !title.to_ascii_lowercase().ends_with("(dlc)") {
                    return None;
                }
                let matches = by_title.get(&norm(title[..title.len() - 5].trim_end()))?;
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
            "platform",
        ] {
            if filled(&row[k]) {
                addon[k] = row[k].clone();
            }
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
    for g in &mut games {
        let id = s(g, "id").to_string();
        g["addons"] = json!(attached.remove(&id).unwrap_or_default());
        releases += list(&g["releases"]).len();
        versions += list(&g["versions"]).len();
        save_json(&dir.join(format!("{id}.json")), g)?;
    }
    used.insert("manifest".into());
    pruning(dir, &used)?;
    Ok(
        json!({"games":games.len(),"releases":releases,"versionGroups":versions,"addons":records.len(),"collections":0,"gamesInCollections":0}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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

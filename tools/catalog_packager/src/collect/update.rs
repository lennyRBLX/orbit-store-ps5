use super::{
    pegasus_providers,
    pspkg::{PspkgEntry, snapshot_index},
    sources::ORBIT_SNAPSHOTS,
    staged::string,
};
use crate::{
    Result,
    io::{read_gzip, read_json, save_pretty_json},
};
use chrono::{DateTime, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(crate) const FETCH_DATE: &str = "lastCatalogueFetchDate";

pub struct UpdateWindow {
    cutoff: NaiveDate,
    fetch_date: Option<NaiveDate>,
}

pub(crate) fn saved_fetch_date(manifest: &Value) -> Result<Option<NaiveDate>> {
    manifest
        .get(FETCH_DATE)
        .map(|date| -> Result<_> {
            Ok(NaiveDate::parse_from_str(
                date.as_str()
                    .ok_or("catalogue fetch date must be YYYY-MM-DD")?,
                "%Y-%m-%d",
            )?)
        })
        .transpose()
}

#[derive(Deserialize, Serialize)]
pub(crate) struct UpdateSelection {
    pub cutoff: String,
    refs: BTreeSet<String>,
}

impl UpdateSelection {
    pub fn contains(&self, reference: &str) -> bool {
        self.refs.contains(reference)
    }

    pub fn matches(&self, row: &Value) -> bool {
        rows(&row["sourceRefs"])
            .filter_map(Value::as_str)
            .any(|reference| self.contains(reference))
    }
}

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn link(row: &Value) -> &str {
    ["url", "browserUrl"]
        .into_iter()
        .map(|key| string(row, key).trim())
        .find(|url| !url.is_empty())
        .unwrap_or_default()
}

fn addition_date(value: &Value) -> Option<NaiveDate> {
    let date = value.as_str()?;
    NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()
        .or_else(|| {
            DateTime::parse_from_rfc3339(date)
                .ok()
                .map(|date| date.with_timezone(&Local).date_naive())
        })
}

fn cached_snapshot(cache: &Path, source: &str) -> Result<Option<Value>> {
    let path = cache.join(format!("{source}.json.gz"));
    path.try_exists()?
        .then(|| -> Result<_> { Ok(serde_json::from_slice(&read_gzip(&path)?)?) })
        .transpose()
}

impl UpdateWindow {
    pub fn load(root: &Path, offline: bool) -> Result<Self> {
        let yesterday = Local::now()
            .date_naive()
            .pred_opt()
            .ok_or("no previous date")?;
        let path = root.join("data/manifest.json");
        let cutoff = saved_fetch_date(&read_json(&path)?)?.unwrap_or(yesterday);
        Ok(Self {
            cutoff,
            // Use the day on which the fetch began, even if packaging crosses midnight.
            fetch_date: (!offline).then(|| cutoff.max(yesterday)),
        })
    }

    pub fn finish(&self, root: &Path) -> Result<()> {
        if let Some(date) = self.fetch_date {
            let path = root.join("data/manifest.json");
            let mut manifest = read_json(&path)?;
            manifest[FETCH_DATE] = json!(date.to_string());
            save_pretty_json(&path, &manifest)?;
            eprintln!("Saved catalogue fetch date: {date}");
        }
        Ok(())
    }

    pub(crate) fn select(
        &self,
        data: &BTreeMap<String, Value>,
        pspkg: &[PspkgEntry],
        cache: &Path,
    ) -> Result<UpdateSelection> {
        let baseline = cache.join("catalogue-source-baseline");
        let cache = if baseline.try_exists()? {
            baseline
        } else {
            cache.join("sources")
        };
        let mut refs = BTreeSet::new();
        let recent = |value: &Value| addition_date(value).map(|date| date > self.cutoff);
        for &source in ORBIT_SNAPSHOTS {
            let Some(doc) = data.get(source) else {
                continue;
            };
            let sections: &[&str] = match source {
                "orbit-games" => continue,
                "orbit-addons" => &["addons"],
                "orbit-v8" | "orbit-catalog" => &["releases", "addons"],
                _ => &["releases"],
            };
            for &section in sections {
                let values = if doc.is_array() { doc } else { &doc[section] };
                for (i, row) in rows(values).enumerate() {
                    if recent(&row["addedAt"]) == Some(true) {
                        refs.insert(format!("{source}:{section}:{i}"));
                    }
                }
            }
        }

        let source = "padrino-upstream";
        let current = &data[source];
        let previous = cached_snapshot(&cache, source)?;
        let old_games: BTreeSet<_> = previous
            .iter()
            .flat_map(|old| rows(&old["games"]).chain(rows(&old["twins"])))
            .map(|row| string(row, "id"))
            .collect();
        let recent_games: BTreeSet<_> = rows(&current["games"])
            .chain(rows(&current["twins"]))
            .filter(|row| {
                recent(&row["added"])
                    .unwrap_or_else(|| previous.is_some() && !old_games.contains(string(row, "id")))
            })
            .map(|row| string(row, "id"))
            .collect();
        let dated_games: BTreeSet<_> = rows(&current["games"])
            .chain(rows(&current["twins"]))
            .filter(|row| recent(&row["added"]).is_some())
            .map(|row| string(row, "id"))
            .collect();
        for (id, releases) in current["releases"]
            .as_object()
            .ok_or("missing Padrino releases")?
        {
            let previous_links: BTreeSet<_> = previous
                .iter()
                .flat_map(|old| rows(&old["releases"][id]))
                .map(link)
                .collect();
            for (i, row) in rows(releases).enumerate() {
                let url = link(row);
                if !url.is_empty()
                    && (recent_games.contains(id.as_str())
                        || (previous.is_some()
                            && !previous_links.contains(url)
                            && (old_games.contains(id.as_str())
                                || !dated_games.contains(id.as_str()))))
                {
                    refs.insert(format!("{source}:releases:{id}:{i}"));
                }
            }
        }

        for provider in pegasus_providers() {
            let source = format!("pegasus-{provider}");
            let previous = cached_snapshot(&cache, &source)?;
            let identity = |row: &Value| {
                (
                    string(row, "titleId").to_owned(),
                    string(row, "title").to_owned(),
                )
            };
            let old_links: BTreeSet<_> = previous
                .iter()
                .flat_map(|old| rows(&old["packages"]))
                .flat_map(|row| {
                    rows(&row["downloadLinks"]).map(|download| (identity(row), link(download)))
                })
                .collect();
            for (i, row) in rows(&data[&source]["packages"]).enumerate() {
                let new = recent(&row["createdAt"]);
                for (j, download) in rows(&row["downloadLinks"]).enumerate() {
                    let url = link(download);
                    if !url.is_empty()
                        && new.unwrap_or_else(|| {
                            previous.is_some() && !old_links.contains(&(identity(row), url))
                        })
                    {
                        refs.insert(format!("{source}:packages:{i}:downloadLinks:{j}"));
                        if string(row, "category").eq_ignore_ascii_case("dlc") {
                            refs.insert(format!("{source}:packages:{i}"));
                        }
                    }
                }
            }
        }

        for platform in ["ps4", "ps5"] {
            let source = format!("pspkg-{platform}");
            let path = cache.join(format!("{source}.html.gz"));
            if path.try_exists()? {
                let (_, old) = snapshot_index(&read_gzip(&path)?, platform)?;
                let old_ids: BTreeSet<_> =
                    old.iter().map(|entry| entry.index_id.as_str()).collect();
                for entry in pspkg.iter().filter(|entry| entry.platform == platform) {
                    if !old_ids.contains(entry.index_id.as_str()) {
                        refs.insert(format!("{source}:{}", entry.ordinal));
                    }
                }
            }
        }
        Ok(UpdateSelection {
            cutoff: self.cutoff.to_string(),
            refs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::save_gzip_json;
    use chrono::TimeZone;
    use std::fs;

    #[test]
    fn selects_additions_after_the_local_cutoff_and_new_undated_indexes() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("orbit-update-selection-{}", std::process::id()));
        let cache = root.join("sources");
        fs::create_dir_all(&cache)?;
        save_gzip_json(
            &cache.join("pegasus-evox-coreos.json.gz"),
            &json!({"packages": [{
                "titleId": "PPSA00001",
                "title": "Known package",
                "downloadLinks": [{"url": "https://example.test/known.pkg"}]
            }]}),
        )?;
        let old_index = br#"<a href="/ps5/original-title-123.html"><span class="gl-t">Original Title</span></a>"#;
        fs::write(cache.join("pspkg-ps5.html.gz"), crate::io::gzip(old_index)?)?;
        let (_, pspkg) = snapshot_index(
            br#"<a href="/ps5/new-slug-123.html"><span class="gl-t">Renamed Title</span></a>
                <a href="/ps5/new-title-124.html"><span class="gl-t">New Title</span></a>"#,
            "ps5",
        )?;
        let window = UpdateWindow {
            cutoff: NaiveDate::from_ymd_opt(2026, 11, 29).unwrap(),
            fetch_date: None,
        };
        let midnight = Local.with_ymd_and_hms(2026, 11, 30, 0, 0, 0).unwrap();
        let previous_day = (midnight - chrono::TimeDelta::seconds(1)).to_rfc3339();
        let mut data: BTreeMap<_, _> = ORBIT_SNAPSHOTS
            .iter()
            .map(|name| (name.to_string(), Value::Null))
            .chain(pegasus_providers().map(|name| (format!("pegasus-{name}"), Value::Null)))
            .collect();
        data.insert(
            "padrino-upstream".into(),
            json!({"games": [], "twins": [], "releases": {}}),
        );
        data.insert(
            "orbit-releases".into(),
            json!([
                {"addedAt": previous_day, "releaseDate": "2026-12-01"},
                {"addedAt": midnight.to_rfc3339(), "releaseDate": "2020-02-02"},
                {"addedAt": "2026-12-01"}
            ]),
        );
        data.insert("pegasus-evox-coreos".into(), json!({"packages": [{
            "titleId": "PPSA00001",
            "title": "Known package",
            "downloadLinks": [{"url": "https://example.test/known.pkg"}, {"url": "https://example.test/new.pkg"}]
        }]}));

        let selected = window.select(&data, &pspkg, &root)?;
        fs::remove_dir_all(&root)?;
        assert_eq!(
            selected.refs,
            BTreeSet::from([
                "orbit-releases:releases:1".into(),
                "orbit-releases:releases:2".into(),
                "pegasus-evox-coreos:packages:0:downloadLinks:1".into(),
                "pspkg-ps5:1".into(),
            ])
        );
        Ok(())
    }

    #[test]
    fn writes_the_fetch_date_when_an_online_update_finishes() -> Result<()> {
        let root = std::env::temp_dir().join(format!("orbit-update-date-{}", std::process::id()));
        fs::create_dir_all(root.join("data"))?;
        let path = root.join("data/manifest.json");
        save_pretty_json(
            &path,
            &json!({ FETCH_DATE: "2026-11-27", "counts": {"games": 1} }),
        )?;
        UpdateWindow::load(&root, true)?.finish(&root)?;
        assert_eq!(read_json(&path)?[FETCH_DATE], "2026-11-27");
        let update = UpdateWindow::load(&root, false)?;
        let expected = update.fetch_date.unwrap().to_string();
        assert_eq!(read_json(&path)?[FETCH_DATE], "2026-11-27");
        update.finish(&root)?;
        let finished = read_json(&path)?;
        fs::remove_dir_all(&root)?;
        assert_eq!(finished[FETCH_DATE], expected);
        assert_eq!(finished["counts"]["games"], 1);
        Ok(())
    }
}

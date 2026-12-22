use super::{
    pspkg::{PspkgEntry, snapshot_index},
    sources::{ORBIT_SNAPSHOTS, PEGASUS_PROVIDERS},
};
use crate::{
    Result,
    io::{read_gzip, sha256_hex},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

pub(crate) struct Snapshots {
    pub data: BTreeMap<String, Value>,
    pub sources: Value,
    pub revisions: Value,
    pub counts: Value,
    pub pspkg_entries: Vec<PspkgEntry>,
}

pub(crate) fn read_snapshots(dir: &Path) -> Result<Snapshots> {
    let published = dir.join("_sources/published-baseline").try_exists()?;
    let names = ORBIT_SNAPSHOTS
        .iter()
        .filter(|_| !published)
        .map(|name| (*name).to_string())
        .chain(
            [
                "atlas-ps4",
                "atlas-ps5",
                "padrino-upstream",
                "atlas-dates",
                "pspkg-ps4",
                "pspkg-ps5",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .chain(
            PEGASUS_PROVIDERS
                .iter()
                .map(|(name, _)| format!("pegasus-{name}")),
        );
    let mut sources = json!({});
    let mut data = BTreeMap::new();
    let mut pspkg_entries = Vec::new();
    for name in names {
        let suffix = if name.starts_with("pspkg-") {
            "html"
        } else {
            "json"
        };
        let file = format!("{name}.{suffix}.gz");
        let path = dir.join("_sources").join(&file);
        let bytes = read_gzip(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        sources[&name] = json!({"file":format!("games/_sources/{file}"),"bytes":bytes.len(),"sha256":sha256_hex(&bytes)});
        let parsed = if let Some(p) = name.strip_prefix("pspkg-") {
            let (rows, entries) = snapshot_index(&bytes, p)?;
            pspkg_entries.extend(entries);
            rows
        } else {
            serde_json::from_slice(&bytes)?
        };
        data.insert(name, parsed);
    }
    let mut feed_counts = json!({});
    if !published {
        for i in 3..=8 {
            let key = format!("orbit-v{i}");
            sources[&key]["url"] = format!(
            "https://raw.githubusercontent.com/saawant12/orbit-store-ps5/main/catalogue-v{i}.enc"
        )
        .into();
            feed_counts[format!("v{i}")] = data[&key]["releases"]
                .as_array()
                .ok_or("missing releases")?
                .len()
                .into();
        }
        for name in ["games", "releases", "addons", "catalog"] {
            sources[format!("orbit-{name}")]["derivedFrom"] = "orbit-v8".into();
        }
    }
    let padrino = &data["padrino-upstream"];
    sources["padrino-upstream"]["url"] = format!(
        "https://github.com/B4ckd0orl/Padrino-Store/tree/{}/app/data",
        padrino["commit"].as_str().ok_or("missing Padrino commit")?
    )
    .into();
    sources["atlas-dates"]["derivedFrom"] = json!(["atlas-ps4", "atlas-ps5"]);
    let mut pspkg = json!({});
    let mut pegasus = json!({});
    for p in ["ps4", "ps5"] {
        sources[format!("atlas-{p}")]["url"] = format!(
            "https://raw.githubusercontent.com/JigSawFr/Atlas/data/platforms/{p}/games.json"
        )
        .into();
        let key = format!("pspkg-{p}");
        sources[&key]["url"] = format!("https://pspkg.com/{p}/{p}-games-list").into();
        pspkg[p] = data[&key].as_array().unwrap().len().into();
    }
    for &(p, url) in PEGASUS_PROVIDERS {
        let key = format!("pegasus-{p}");
        sources[&key]["url"] = url.into();
        pegasus[p] = data[&key]["packages"]
            .as_array()
            .ok_or("missing packages")?
            .len()
            .into();
    }
    let len = |v: &Value| v.as_array().map(Vec::len).ok_or("expected an array");
    let release_count = padrino["releases"]
        .as_object()
        .ok_or("missing Padrino releases")?
        .values()
        .map(len)
        .collect::<std::result::Result<Vec<_>, _>>()?
        .into_iter()
        .sum::<usize>();
    let mut input = json!({
        "padrinoGames": len(&padrino["games"])? + len(&padrino["twins"])?,
        "padrinoReleaseRows": release_count,
        "pegasusPackages": pegasus,
        "pspkgIndexEntries": pspkg
    });

    let mut revisions = json!({"padrinoCommit": padrino["commit"]});
    if !published {
        input["orbitFeedRows"] = feed_counts;
        input["officialOrbitGames"] = len(&data["orbit-games"])?.into();
        input["officialOrbitReleases"] = len(&data["orbit-releases"])?.into();
        revisions["orbitFeed"] = data["orbit-v8"]["revision"].clone();
    }
    Ok(Snapshots {
        data,
        sources,
        revisions,
        counts: input,
        pspkg_entries,
    })
}

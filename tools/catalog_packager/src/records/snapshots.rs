use super::{Result, games, save_json};
use crate::matcher::parse_pspkg_index;
use flate2::read::GzDecoder;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, io::Read, path::Path};

const PROVIDERS: &[(&str, &str)] = &[
    ("dlps", "https://pegasus-dl.dev/catalogs/dlps.json"),
    ("pippo-exfat", "https://pegasus-dl.dev/catalogs/pippo.json"),
    ("pfs", "https://pegasus-dl.dev/catalogs/pfs.json"),
    (
        "evox-coreos",
        "https://raw.githubusercontent.com/nexgen999/evoX-CoreOS/refs/heads/main/json/pegasus-dl/catalog.json",
    ),
    ("zer0", "https://pegasus-dl.dev/catalogs/zer0.json"),
];

fn index(bytes: &[u8], platform: &str) -> Result<Value> {
    let entries = parse_pspkg_index(std::str::from_utf8(bytes)?, platform)?;
    let rows = entries
        .into_iter()
        .map(|entry| {
            let href = entry
                .page_url
                .strip_prefix("https://pspkg.com")
                .ok_or("invalid PSPKG index URL")?;
            Ok(json!({"href": href, "title": entry.title}))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Value::Array(rows))
}
pub(super) fn build(root: &Path) -> Result<()> {
    let dir = root.join(".tmp/games");
    let mut names = (3..=8).map(|i| format!("orbit-v{i}")).collect::<Vec<_>>();
    names.extend(
        [
            "orbit-games",
            "orbit-releases",
            "orbit-addons",
            "orbit-catalog",
            "atlas-ps4",
            "atlas-ps5",
            "padrino-upstream",
            "atlas-dates",
            "pspkg-ps4",
            "pspkg-ps5",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    names.extend(PROVIDERS.iter().map(|(n, _)| format!("pegasus-{n}")));
    let mut sources = json!({});
    let mut data = BTreeMap::new();
    for name in names {
        let suffix = if name.starts_with("pspkg-") {
            "html"
        } else {
            "json"
        };
        let file = format!("{name}.{suffix}.gz");
        let path = dir.join("_sources").join(&file);
        let mut bytes = Vec::new();
        GzDecoder::new(fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?)
            .read_to_end(&mut bytes)?;
        sources[&name] = json!({"file":format!("games/_sources/{file}"),"bytes":bytes.len(),"sha256":format!("{:x}",Sha256::digest(&bytes))});
        let parsed = if let Some(p) = name.strip_prefix("pspkg-") {
            index(&bytes, p)?
        } else {
            serde_json::from_slice(&bytes)?
        };
        data.insert(name, parsed);
    }
    let mut feed_counts = json!({});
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
    for &(p, url) in PROVIDERS {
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
    let input = json!({
        "orbitFeedRows": feed_counts,
        "officialOrbitGames": len(&data["orbit-games"])?,
        "officialOrbitReleases": len(&data["orbit-releases"])?,
        "padrinoGames": len(&padrino["games"])? + len(&padrino["twins"])?,
        "padrinoReleaseRows": release_count,
        "pegasusPackages": pegasus,
        "pspkgIndexEntries": pspkg
    });
    let outputs = games::build(&dir, &data, PROVIDERS)?;
    let manifest = json!({
        "schemaVersion": 1,
        "generatedAt": chrono::Utc::now().to_rfc3339(),
        "sources": sources,
        "sourceRevisions": {"orbitFeed": data["orbit-v8"]["revision"], "padrinoCommit": padrino["commit"]},
        "sourceCounts": input,
        "outputCounts": outputs,
        "notes": [
            "Official feed snapshots retain original rows; derived snapshots group games and add-ons by ID.",
            "Game releases merge by platform and exact URL; each row keeps source references.",
            "Franchise collections use conservative title matching and explicit series names."
        ]
    });
    save_json(&dir.join("manifest.json"), &manifest)?;
    println!("{}", json!({"sourceCounts":input,"outputCounts":outputs}));
    Ok(())
}

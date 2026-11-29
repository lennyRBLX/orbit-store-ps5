use super::{Result, gunzip, gzip};
use chrono::NaiveDate;
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    process::Command,
};

pub(super) const ORBIT_SNAPSHOTS: &[&str] = &[
    "orbit-v3",
    "orbit-v4",
    "orbit-v5",
    "orbit-v6",
    "orbit-v7",
    "orbit-v8",
    "orbit-games",
    "orbit-releases",
    "orbit-addons",
    "orbit-catalog",
];

fn save_snapshot(stage: &Path, name: &str, value: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    fs::write(stage.join(name), gzip(&bytes)?)?;
    Ok(())
}

fn dates(feed: &Value, platform: &str, prefix: &str) -> Result<BTreeMap<String, String>> {
    if feed["schema"] != 1 || feed["platform"] != platform {
        return Err(format!("unexpected Atlas {platform} schema").into());
    }
    let pattern = Regex::new(&format!(
        r"^(?:[A-Z]{{2}}[0-9]{{4}}-)?({prefix}[0-9]{{5}})(?:_[0-9]{{2}}-[A-Z0-9]+)?$"
    ))?;
    let mut candidates: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for game in feed["games"]
        .as_object()
        .ok_or("expected Atlas games object")?
        .values()
    {
        let raw = &game["release"];
        let raw = raw
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| raw.to_string());
        if raw.len() != 8 || raw.starts_with("0000") || !raw.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(date) = NaiveDate::parse_from_str(&raw, "%Y%m%d") else {
            continue;
        };
        for product in game["ps_product"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if let Some(m) = pattern.captures(product) {
                candidates
                    .entry(m[1].to_string())
                    .or_default()
                    .insert(date.to_string());
            }
        }
    }
    Ok(candidates
        .into_iter()
        .filter_map(|(id, mut values)| {
            (values.len() == 1).then(|| (id, values.pop_first().unwrap()))
        })
        .collect())
}

pub(super) fn stage_atlas_dates(stage: &Path) -> Result<()> {
    let mut all = BTreeMap::new();
    for (platform, prefix) in [("ps4", "CUSA"), ("ps5", "PPSA")] {
        let bytes = gunzip(&stage.join(format!("atlas-{platform}.json.gz")))?;
        let parsed = dates(&serde_json::from_slice(&bytes)?, platform, prefix)?;
        if parsed.is_empty() {
            return Err(format!("Atlas {platform} has no usable release dates").into());
        }
        all.extend(parsed);
    }
    save_snapshot(stage, "atlas-dates.json.gz", &serde_json::to_value(all)?)
}

fn js_array(module: &str, name: &str) -> Result<Value> {
    let assignment = Regex::new(&format!(r"(?m)^\s*var {name}\s*=\s*\["))?
        .find(module)
        .ok_or_else(|| format!("missing Padrino {name} assignment"))?;
    let bytes = &module.as_bytes()[assignment.end() - 1..];
    let mut stream = serde_json::Deserializer::from_slice(bytes).into_iter::<Vec<Value>>();
    Ok(Value::Array(stream.next().ok_or("missing Padrino array")??))
}

pub(super) fn stage_padrino(checkout: &Path, stage: &Path) -> Result<()> {
    let data = checkout.join("app/data");
    let module = fs::read_to_string(data.join("catalog.js"))?;
    let revision = Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(["rev-parse", "HEAD"])
        .output()?;
    if !revision.status.success() {
        return Err("could not read Padrino checkout revision".into());
    }
    let mut source = json!({
        "commit": std::str::from_utf8(&revision.stdout)?.trim(),
        "games": js_array(&module, "games")?,
        "twins": js_array(&module, "twins")?,
    });
    for name in ["pages", "releases"] {
        let mut entries = serde_json::Map::new();
        let directory = data.join(name);
        if !directory.try_exists()? {
            source[name] = Value::Object(entries);
            continue;
        }
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.extension().is_some_and(|s| s == "json") {
                let key = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .ok_or("invalid Padrino filename")?;
                entries.insert(key.to_string(), serde_json::from_slice(&fs::read(&path)?)?);
            }
        }
        source[name] = Value::Object(entries);
    }
    save_snapshot(stage, "padrino-upstream.json.gz", &source)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_only_the_assigned_array() {
        let js = "var games = null;\n  var games = [\"a];\"];\nvar twins = [];\n";
        assert_eq!(js_array(js, "games").unwrap(), json!(["a];"]));
        assert_eq!(js_array(js, "twins").unwrap(), json!([]));
        assert!(js_array("var games = {};", "games").is_err());
    }
}

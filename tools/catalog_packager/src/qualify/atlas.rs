use crate::{
    Result,
    io::{read_gzip, save_gzip_json},
};
use chrono::NaiveDate;
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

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

pub fn stage_atlas_dates(stage: &Path) -> Result<()> {
    let mut all = BTreeMap::new();
    for (platform, prefix) in [("ps4", "CUSA"), ("ps5", "PPSA")] {
        let bytes = read_gzip(&stage.join(format!("atlas-{platform}.json.gz")))?;
        let parsed = dates(&serde_json::from_slice(&bytes)?, platform, prefix)?;
        if parsed.is_empty() {
            return Err(format!("Atlas {platform} has no usable release dates").into());
        }
        all.extend(parsed);
    }
    save_gzip_json(
        &stage.join("atlas-dates.json.gz"),
        &serde_json::to_value(all)?,
    )
}

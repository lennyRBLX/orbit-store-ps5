use super::download_probes::{Probe, ProbeKind, ProbeTask, direct_extension, host, refresh};
use crate::{
    Result,
    collect::staged::{releases, source_names, string, strings},
    schema::DownloadLinkInfo,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};

pub(crate) fn url(row: &Value) -> &str {
    let link = row
        .get("url")
        .or_else(|| row.get("browserUrl"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let host = host(link);
    if matches!(host.split(':').next(), Some("pspkg.com" | "www.pspkg.com")) {
        ""
    } else {
        link
    }
}

fn source_versions(row: &Value) -> Vec<String> {
    let mut versions = strings(row.get("versions"));
    let direct = string(row, "version");
    if !direct.is_empty() && !versions.iter().any(|version| version == direct) {
        versions.push(direct.to_string());
    }
    versions.retain(|version| {
        !matches!(
            version.to_ascii_lowercase().as_str(),
            "unknown" | "none" | "n/a"
        )
    });
    versions.sort();
    versions.dedup();
    versions
}

fn source_size(row: &Value) -> Option<u64> {
    row.get("sizeBytes")
        .and_then(|value| {
            value.as_u64().or_else(|| {
                value
                    .as_array()
                    .and_then(|items| items.iter().filter_map(Value::as_u64).min())
            })
        })
        .filter(|size| *size > 0)
}

fn extension(row: &Value, filename: &str, link: &str) -> String {
    if let Some(found) = direct_extension(filename).or_else(|| direct_extension(link)) {
        return found;
    }
    let compression = strings(row.get("compressions"))
        .first()
        .cloned()
        .unwrap_or_else(|| string(row, "compression").to_string())
        .to_ascii_lowercase();
    if matches!(compression.as_str(), "rar" | "zip" | "7z" | "zst") {
        return compression;
    }
    let format = strings(row.get("formats"))
        .first()
        .cloned()
        .unwrap_or_else(|| string(row, "format").to_string())
        .to_ascii_lowercase();
    match format.as_str() {
        "pkg" | "fpkg" => "pkg",
        "ffpfsc" => "ffpfsc",
        "exfat" => "exfat",
        _ => "",
    }
    .to_string()
}

pub(crate) fn link_info(
    row: &Value,
    probes: &HashMap<String, Probe>,
    catalogues: Vec<String>,
) -> DownloadLinkInfo {
    let link = url(row).to_string();
    let probe = probes.get(&link);
    let names = source_names(row);
    let versions = source_versions(row);
    let file_name = probe
        .and_then(|value| value.file_name.clone())
        .or_else(|| {
            names
                .iter()
                .find(|name| direct_extension(name).is_some())
                .cloned()
        })
        .or_else(|| {
            names
                .iter()
                .find(|name| !name.ends_with(".binary") && !name.contains("-game-unknown-"))
                .cloned()
        })
        .or_else(|| {
            let path = link.split(['?', '#']).next().unwrap_or(&link);
            if direct_extension(path).is_some() {
                Some(path.rsplit('/').next().unwrap_or("").to_string())
            } else {
                None
            }
        })
        .unwrap_or_default();
    let file_size_bytes = probe
        .and_then(|value| value.size_bytes)
        .or_else(|| source_size(row));
    let game_version = versions
        .first()
        .cloned()
        .or_else(|| probe.and_then(|value| value.version.clone()))
        .unwrap_or_default();
    let file_extension = probe
        .and_then(|value| value.extension.clone())
        .unwrap_or_else(|| extension(row, &file_name, &link));
    let mut catalogue_sources = catalogues;
    catalogue_sources.sort();
    catalogue_sources.dedup();
    DownloadLinkInfo {
        link,
        file_name: file_name.clone(),
        file_size_bytes,
        game_version: game_version.clone(),
        file_extension,
        catalogue_sources,
        metadata_status: probe.map_or("catalogue_only".into(), |value| value.status.clone()),
        probed_at_unix_seconds: probe.map_or(0, |value| value.fetched_at),
        metadata_evidence: probe
            .map_or("catalogue snapshot".into(), |value| value.evidence.clone()),
        alternate_file_names: names
            .into_iter()
            .filter(|name| name != &file_name)
            .collect(),
        alternate_game_versions: versions
            .into_iter()
            .filter(|version| version != &game_version)
            .collect(),
        file_size_is_estimate: probe
            .is_some_and(|value| value.status == "ok_html" && value.size_bytes.is_some()),
        playstation_title_id: string(row, "playStationTitleId").to_string(),
    }
}

fn probe_tasks(games: &[Value], addons: &[Value]) -> Vec<ProbeTask> {
    let mut tasks = BTreeMap::<String, ProbeKind>::new();
    let mut consider = |row: &Value| {
        let link = url(row);
        if !link.starts_with("https://") && !link.starts_with("http://") {
            return;
        }
        let kind = if direct_extension(link).is_some() {
            if source_size(row).is_some() && !source_names(row).is_empty() {
                return;
            }
            ProbeKind::Head
        } else {
            ProbeKind::Html
        };
        tasks
            .entry(link.to_string())
            .and_modify(|old| {
                if kind == ProbeKind::Html {
                    *old = kind;
                }
            })
            .or_insert(kind);
    };
    for game in games.iter().chain(addons) {
        for row in releases(game) {
            consider(row);
        }
    }
    tasks
        .into_iter()
        .map(|(url, kind)| ProbeTask { url, kind })
        .collect()
}

pub(crate) fn qualify_links(
    games: &[Value],
    addons: &[Value],
    cache_path: &Path,
    fetch: bool,
    retry_failed: bool,
    limit: Option<usize>,
    workers: usize,
) -> Result<(usize, HashMap<String, Probe>)> {
    let tasks = probe_tasks(games, addons);
    let task_count = tasks.len();
    let task_urls: HashSet<_> = tasks.iter().map(|task| task.url.as_str()).collect();
    let probes = refresh(
        tasks.clone(),
        cache_path,
        fetch,
        retry_failed,
        limit,
        workers,
    )?
    .into_iter()
    .filter(|(url, _)| task_urls.contains(url.as_str()))
    .collect();
    Ok((task_count, probes))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pspkg_urls_are_not_packaged_as_downloads() {
        for link in [
            "https://pspkg.com/ps4/download-example.html",
            "https://www.pspkg.com:443/ps5/download-example.html",
        ] {
            assert_eq!(url(&json!({"url": link})), "");
        }
        assert_eq!(
            url(&json!({"url": "https://other.example/game.pkg"})),
            "https://other.example/game.pkg"
        );
    }
}

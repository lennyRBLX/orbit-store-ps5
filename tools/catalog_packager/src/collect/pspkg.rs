use crate::{Result, io::read_gzip};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

#[derive(Clone, Debug)]
pub(crate) struct PspkgEntry {
    pub platform: String,
    pub index_id: String,
    pub title: String,
    pub page_url: String,
    pub ordinal: usize,
}

fn parse_pspkg_index(html: &str, platform: &str) -> std::result::Result<Vec<PspkgEntry>, String> {
    let anchor = Regex::new(r#"(?is)<a\s+[^>]*href="(/ps[45]/[^"<>]+?-\d+\.html)"[^>]*>.*?<span\s+[^>]*class="gl-t"[^>]*>(.*?)</span>"#)
        .map_err(|error| error.to_string())?;
    let id = Regex::new(r"-(\d+)\.html$").map_err(|error| error.to_string())?;
    let mut entries = Vec::new();
    for cap in anchor.captures_iter(html) {
        let href = &cap[1];
        if !href.starts_with(&format!("/{platform}/")) {
            continue;
        }
        let Some(index_id) = id.captures(href).map(|match_| match_[1].to_string()) else {
            continue;
        };
        let title = html_escape::decode_html_entities(&cap[2])
            .trim()
            .to_string();
        if title.is_empty() {
            continue;
        }
        entries.push(PspkgEntry {
            platform: platform.to_string(),
            index_id,
            title,
            page_url: format!("https://pspkg.com{href}"),
            ordinal: entries.len(),
        });
    }
    let unique: BTreeSet<_> = entries
        .iter()
        .map(|entry| entry.page_url.as_str())
        .collect();
    if unique.len() != entries.len() {
        return Err(format!("duplicate {platform} PSPKG index URLs"));
    }
    Ok(entries)
}

pub(super) fn snapshot_index(bytes: &[u8], platform: &str) -> Result<(Value, Vec<PspkgEntry>)> {
    let entries = parse_pspkg_index(std::str::from_utf8(bytes)?, platform)?;
    let rows = entries
        .iter()
        .map(|entry| {
            let href = entry
                .page_url
                .strip_prefix("https://pspkg.com")
                .ok_or("invalid PSPKG index URL")?;
            Ok(json!({"href": href, "title": entry.title}))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((Value::Array(rows), entries))
}

pub(crate) fn read_staged_index(root: &Path, platform: &str) -> Result<Vec<PspkgEntry>> {
    let html = String::from_utf8(read_gzip(
        &root.join(format!(".tmp/games/_sources/pspkg-{platform}.html.gz")),
    )?)?;
    Ok(parse_pspkg_index(&html, platform)?)
}

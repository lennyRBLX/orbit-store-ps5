mod collections;
mod games;
mod snapshots;
use regex::Regex;
use serde_json::Value;
use std::{collections::BTreeSet, fs, path::Path, sync::LazyLock};
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn read_json(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(
        &fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?,
    )?)
}
fn save_json(path: &Path, value: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, bytes)?;
    fs::rename(tmp, path)?;
    Ok(())
}
fn pruning(dir: &Path, keep: &BTreeSet<String>) -> Result<()> {
    for item in fs::read_dir(dir)? {
        let path = item?.path();
        if path.extension().is_some_and(|s| s == "json")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| !keep.contains(s))
        {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}
fn casefold(s: &str) -> String {
    s.case_fold().collect()
}

fn norm(title: &str) -> String {
    static PLATFORM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\s*\((?:PS4|PS5)\)\s*$").unwrap());
    static EDITION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:\s*[-:()]\s*|\s+)(?:digital\s+)?(?:standard|deluxe|ultimate|gold|complete|definitive|premium|special|collector'?s|game of the year|goty)\s+edition\)?$").unwrap()
    });
    static SEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}_]+").unwrap());
    let full = title.nfkc().collect::<String>().replace(['™', '®'], "");
    let full = PLATFORM.replace(&full, "");
    let full = casefold(&EDITION.replace(&full, ""))
        .replace('&', " and ")
        .replace(['\'', '’'], "");
    SEP.replace_all(&full, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn slug(title: &str) -> String {
    static SEP: LazyLock<Regex> = LazyLock::new(|| Regex::new("[^a-z0-9]+").unwrap());
    let ascii = title
        .nfkd()
        .filter(char::is_ascii)
        .collect::<String>()
        .to_lowercase();
    let name = SEP.replace_all(&ascii, "-");
    let name = name.trim_matches('-');
    if name.is_empty() {
        "untitled".to_string()
    } else {
        name[..name.len().min(100)].to_string()
    }
}
pub fn collections(root: &Path) -> Result<()> {
    let path = root.join(".tmp/games/manifest.json");
    let mut manifest = read_json(&path)?;
    let counts = collections::build(root)?;
    manifest["outputCounts"]
        .as_object_mut()
        .ok_or("manifest lacks outputCounts")?
        .extend(counts.as_object().unwrap().clone());
    save_json(&path, &manifest)?;
    println!("{counts}");
    Ok(())
}

pub fn games(root: &Path) -> Result<()> {
    snapshots::build(root)
}

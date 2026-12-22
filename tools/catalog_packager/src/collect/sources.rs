use super::{insights, padrino};
use crate::{
    Result,
    io::{gzip, read_gzip, run_command},
};
use reqwest::blocking::Client;
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

const PADRINO_REPO: &str = "https://github.com/B4ckd0orl/Padrino-Store.git";
pub(super) const PEGASUS_PROVIDERS: &[(&str, &str)] = &[
    ("dlps", "https://pegasus-dl.dev/catalogs/dlps.json"),
    ("pippo-exfat", "https://pegasus-dl.dev/catalogs/pippo.json"),
    ("pfs", "https://pegasus-dl.dev/catalogs/pfs.json"),
    (
        "evox-coreos",
        "https://raw.githubusercontent.com/nexgen999/evoX-CoreOS/refs/heads/main/json/pegasus-dl/catalog.json",
    ),
    ("zer0", "https://pegasus-dl.dev/catalogs/zer0.json"),
];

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

const INDEXES: &[(&str, &str)] = &[
    ("pspkg-ps4.html", "https://pspkg.com/ps4/ps4-games-list"),
    ("pspkg-ps5.html", "https://pspkg.com/ps5/ps5-games-list"),
    (
        "atlas-ps4.json",
        "https://raw.githubusercontent.com/JigSawFr/Atlas/data/platforms/ps4/games.json",
    ),
    (
        "atlas-ps5.json",
        "https://raw.githubusercontent.com/JigSawFr/Atlas/data/platforms/ps5/games.json",
    ),
];

#[derive(Default, Serialize, Deserialize)]
struct HttpValidator {
    etag: Option<String>,
    last_modified: Option<String>,
}

#[derive(PartialEq)]
struct IndexCopy {
    size: u64,
    staged: SystemTime,
    cached: SystemTime,
}

impl IndexCopy {
    fn unchanged(stage: &Path, cache: &Path) -> Option<Self> {
        let staged = fs::metadata(stage).ok()?;
        let cached = fs::metadata(cache).ok()?;
        if staged.len() != cached.len() {
            return None;
        }
        Some(Self {
            size: staged.len(),
            staged: staged.modified().ok()?,
            cached: cached.modified().ok()?,
        })
    }
}

pub struct PreparedSources {
    cache: PathBuf,
    stage: PathBuf,
    validator_path: PathBuf,
    validators: BTreeMap<String, HttpValidator>,
    reused_indexes: BTreeMap<PathBuf, IndexCopy>,
}

impl PreparedSources {
    fn reuse_index(&mut self, cache: &Path, stage: &Path) -> Result<()> {
        copy_cache(cache, stage)?;
        // The stage lock covers prepare through persist. Track only immutable
        // index copies, and fall back to writeback if either file changes.
        if let Some(copy) = IndexCopy::unchanged(stage, cache) {
            self.reused_indexes.insert(stage.to_owned(), copy);
        }
        Ok(())
    }

    pub fn persist(&self, published_online: bool) -> Result<()> {
        let baseline = self.cache.with_file_name("catalogue-source-baseline");
        let initialize = !baseline.try_exists()?;
        fs::create_dir_all(&baseline)?;
        for entry in fs::read_dir(&self.stage)? {
            let path = entry?.path();
            if path.extension().is_some_and(|extension| extension == "gz")
                || insights::is_snapshot(&path)
            {
                let name = path.file_name().ok_or("snapshot name missing")?;
                let cached = self.cache.join(name);
                if let Some(name) = name.to_str()
                    && (name.starts_with("pegasus-")
                        || name.starts_with("pspkg-")
                        || name == "padrino-upstream.json.gz")
                {
                    let snapshot = baseline.join(name);
                    if published_online {
                        copy_snapshot(&path, &snapshot)?;
                    } else if initialize && cached.is_file() {
                        copy_snapshot(&cached, &snapshot)?;
                    }
                }
                if let Some(copy) = self.reused_indexes.get(&path)
                    && IndexCopy::unchanged(&path, &cached).as_ref() == Some(copy)
                {
                    continue;
                }
                copy_snapshot(&path, &cached)?;
            }
        }
        fs::write(
            &self.validator_path,
            serde_json::to_vec_pretty(&self.validators)?,
        )?;
        Ok(())
    }
}

fn copy_snapshot(source: &Path, target: &Path) -> Result<()> {
    let temp = target.with_extension("tmp");
    fs::copy(source, &temp)?;
    fs::rename(temp, target)?;
    Ok(())
}
fn copy_cache(cache: &Path, stage: &Path) -> Result<()> {
    if !cache.is_file() {
        return Err(format!("missing cached catalogue: {}", cache.display()).into());
    }
    let mut decoder = flate2::read::GzDecoder::new(fs::File::open(cache)?);
    std::io::copy(&mut decoder, &mut std::io::sink())?;
    fs::copy(cache, stage)?;
    Ok(())
}

fn fetch_index(
    client: &Client,
    name: &str,
    url: &str,
    sources: &mut PreparedSources,
    offline: bool,
) -> Result<()> {
    let cache = sources.cache.join(format!("{name}.gz"));
    let stage = sources.stage.join(format!("{name}.gz"));
    if offline {
        return sources.reuse_index(&cache, &stage);
    }
    let mut request = client.get(url);
    if cache.is_file()
        && let Some(validator) = sources.validators.get(name)
    {
        if let Some(etag) = &validator.etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        if let Some(modified) = &validator.last_modified {
            request = request.header(IF_MODIFIED_SINCE, modified);
        }
    }
    let response = request.send()?;
    if response.status().as_u16() == 304 {
        eprintln!("Unchanged: {name}");
        return sources.reuse_index(&cache, &stage);
    }
    if !response.status().is_success() || response.url().as_str() != url {
        return Err(format!(
            "unexpected response for {url}: {} {}",
            response.status(),
            response.url()
        )
        .into());
    }
    const INDEX_LIMIT: u64 = 12_000_000;
    if response
        .content_length()
        .is_some_and(|size| size > INDEX_LIMIT)
    {
        return Err(format!("catalogue exceeds 12 MB: {url}").into());
    }
    let validator = HttpValidator {
        etag: response
            .headers()
            .get(ETAG)
            .and_then(|header| header.to_str().ok())
            .map(str::to_string),
        last_modified: response
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|header| header.to_str().ok())
            .map(str::to_string),
    };
    let mut body = Vec::new();
    response.take(INDEX_LIMIT + 1).read_to_end(&mut body)?;
    if body.len() as u64 > INDEX_LIMIT || body.is_empty() {
        return Err(format!("invalid catalogue length for {url}: {}", body.len()).into());
    }
    if name.ends_with(".json") {
        serde_json::from_slice::<Value>(&body)?;
    } else if !body
        .windows(5)
        .any(|bytes| bytes.eq_ignore_ascii_case(b"<html"))
    {
        return Err(format!("expected HTML catalogue: {url}").into());
    }
    fs::write(&stage, gzip(&body)?)?;
    sources.validators.insert(name.to_string(), validator);
    eprintln!("Fetched {name}: {} bytes", body.len());
    Ok(())
}

fn upstream_commit() -> Result<String> {
    let output = Command::new("git")
        .args(["ls-remote", PADRINO_REPO, "HEAD"])
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "Padrino revision lookup failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let stdout = String::from_utf8(output.stdout)?;
    Ok(stdout
        .split_whitespace()
        .next()
        .ok_or("Padrino revision is empty")?
        .to_string())
}

fn cached_padrino_commit(path: &Path) -> Result<String> {
    let value: Value = serde_json::from_slice(&read_gzip(path)?)?;
    Ok(value
        .get("commit")
        .and_then(Value::as_str)
        .ok_or("cached Padrino commit missing")?
        .to_string())
}

fn padrino_checkout(
    root: &Path,
    checkout: Option<&Path>,
    sources: &PreparedSources,
    offline: bool,
) -> Result<Option<PathBuf>> {
    if let Some(path) = checkout {
        return Ok(Some(path.canonicalize()?));
    }
    let name = "padrino-upstream.json";
    let cache = sources.cache.join(format!("{name}.gz"));
    let stage = sources.stage.join(format!("{name}.gz"));
    if offline {
        copy_cache(&cache, &stage)?;
        return Ok(None);
    }
    let commit = upstream_commit()?;
    if cache.is_file() && cached_padrino_commit(&cache)? == commit {
        fs::copy(&cache, &stage)?;
        eprintln!("Padrino unchanged at {commit}");
        return Ok(None);
    }
    let checkout = root.join(".tmp/padrino-checkout");
    run_command(
        Command::new("git")
            .args([
                "clone",
                "--depth",
                "1",
                "--filter=blob:none",
                "--sparse",
                PADRINO_REPO,
            ])
            .arg(&checkout),
        "Clone current Padrino data",
    )?;
    run_command(
        Command::new("git")
            .arg("-C")
            .arg(&checkout)
            .args(["sparse-checkout", "set", "app/data"]),
        "Select Padrino app/data",
    )?;
    Ok(Some(checkout))
}

pub fn prepare_sources(
    root: &Path,
    stage_dir: &Path,
    orbit_sources: Option<&Path>,
    checkout: Option<&Path>,
    offline: bool,
) -> Result<PreparedSources> {
    let validator_path = root.join("data/.cache/source-http.json");
    let validators = if validator_path.is_file() {
        serde_json::from_slice(&fs::read(&validator_path)?)?
    } else {
        BTreeMap::new()
    };
    let mut sources = PreparedSources {
        cache: root.join("data/.cache/sources"),
        stage: stage_dir.to_path_buf(),
        validator_path,
        validators,
        reused_indexes: BTreeMap::new(),
    };
    let client = Client::builder()
        .timeout(Duration::from_secs(45))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("OrbitCatalogueStage/1.0 (public metadata)")
        .build()?;
    // These inputs are supplied by the Orbit records producer.
    if let Some(orbit_sources) = orbit_sources {
        for name in ORBIT_SNAPSHOTS {
            let file = format!("{name}.json.gz");
            let source = orbit_sources.join(&file);
            fs::copy(&source, stage_dir.join(&file)).map_err(|err| {
                format!(
                    "prepared Orbit snapshot {}: {err}; use --orbit-sources DIR",
                    source.display()
                )
            })?;
        }
    } else {
        fs::write(stage_dir.join("published-baseline"), b"")?;
    }
    eprintln!("Fetch new catalogue indexes");
    let indexes = PEGASUS_PROVIDERS
        .iter()
        .map(|&(name, url)| (format!("pegasus-{name}.json"), url))
        .chain(INDEXES.iter().map(|&(name, url)| (name.to_string(), url)));
    for (name, url) in indexes {
        fetch_index(&client, &name, url, &mut sources, offline)?;
    }
    if let Some(checkout) = padrino_checkout(root, checkout, &sources, offline)? {
        padrino::stage(&checkout, stage_dir)?;
    }
    insights::prepare(&sources.cache, stage_dir, offline)?;
    Ok(sources)
}

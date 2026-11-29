use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

#[allow(dead_code)]
#[path = "../matcher.rs"]
mod matcher;
#[path = "../provider_sources.rs"]
mod provider_sources;
#[path = "../records/mod.rs"]
mod records;
use flate2::read::GzDecoder;
use flate2::{Compression, GzBuilder};
use reqwest::blocking::Client;
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use serde::{Deserialize, Serialize};
use serde_json::Value;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const PADRINO_REPO: &str = "https://github.com/B4ckd0orl/Padrino-Store.git";
const REMOTE: &[(&str, &str)] = &[
    (
        "pegasus-dlps.json",
        "https://pegasus-dl.dev/catalogs/dlps.json",
    ),
    (
        "pegasus-pippo-exfat.json",
        "https://pegasus-dl.dev/catalogs/pippo.json",
    ),
    (
        "pegasus-pfs.json",
        "https://pegasus-dl.dev/catalogs/pfs.json",
    ),
    (
        "pegasus-evox-coreos.json",
        "https://raw.githubusercontent.com/nexgen999/evoX-CoreOS/refs/heads/main/json/pegasus-dl/catalog.json",
    ),
    (
        "pegasus-zer0.json",
        "https://pegasus-dl.dev/catalogs/zer0.json",
    ),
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

#[derive(Copy, Clone, PartialEq, Eq)]
enum Action {
    Build,
    Games,
    Collections,
}

struct Options {
    action: Action,
    root: PathBuf,
    orbit_sources: PathBuf,
    padrino_checkout: Option<PathBuf>,
    offline: bool,
    skip_html: bool,
    keep_stage: bool,
}

struct SourcePaths<'a> {
    cache: &'a Path,
    stage: &'a Path,
}

fn options() -> Result<Options> {
    let default_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut root = default_root;
    let mut orbit_sources = None;
    let mut padrino_checkout = None;
    let mut offline = false;
    let mut skip_html = false;
    let mut keep_stage = false;
    let mut args = env::args().skip(1).peekable();
    let action = match args.peek().map(String::as_str) {
        Some("games") => Action::Games,
        Some("collections") => Action::Collections,
        Some("build") | None => Action::Build,
        Some(arg) if arg.starts_with('-') => Action::Build,
        Some(cmd) => return Err(format!("unknown command {cmd}; run catalog-stage --help").into()),
    };
    if args.peek().is_some_and(|arg| !arg.starts_with('-')) {
        args.next();
    }
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => root = PathBuf::from(args.next().ok_or("--root needs a path")?),
            "--orbit-sources" => {
                orbit_sources = Some(PathBuf::from(
                    args.next().ok_or("--orbit-sources needs a path")?,
                ))
            }
            "--padrino-checkout" => {
                padrino_checkout = Some(PathBuf::from(
                    args.next().ok_or("--padrino-checkout needs a path")?,
                ));
            }
            "--offline" => offline = true,
            "--skip-html" => skip_html = true,
            "--keep-stage" => keep_stage = true,
            "--help" | "-h" => {
                println!(
                    "Usage: catalog-stage [build] [--root PATH] [--orbit-sources PATH] [--padrino-checkout PATH] [--offline] [--skip-html] [--keep-stage]\n       catalog-stage games|collections [--root PATH]\n\nBuild refreshes sources, stages records, and packages Protobuf. Run games or collections to rebuild a single step from an existing stage."
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }
    if action != Action::Build
        && (orbit_sources.is_some()
            || padrino_checkout.is_some()
            || offline
            || skip_html
            || keep_stage)
    {
        return Err("games and collections accept only --root".into());
    }
    let root = root.canonicalize()?;
    Ok(Options {
        action,
        orbit_sources: orbit_sources.unwrap_or_else(|| root.join("data/.cache/sources")),
        root,
        padrino_checkout,
        offline,
        skip_html,
        keep_stage,
    })
}

fn run(command: &mut Command, label: &str) -> Result<()> {
    eprintln!("{label}");
    let status = command.status()?;
    if !status.success() {
        return Err(format!("{label} failed with {status}").into());
    }
    Ok(())
}

fn gunzip(path: &Path) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    GzDecoder::new(fs::File::open(path)?).read_to_end(&mut body)?;
    Ok(body)
}

fn gzip(body: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::best());
    encoder.write_all(body)?;
    Ok(encoder.finish()?)
}

fn copy_cache(cache: &Path, stage: &Path) -> Result<()> {
    if !cache.is_file() {
        return Err(format!("missing cached catalogue: {}", cache.display()).into());
    }
    gunzip(cache)?;
    fs::copy(cache, stage)?;
    Ok(())
}

fn remove_stage(stage: &Path) -> Result<()> {
    for attempt in 0..6 {
        match fs::remove_dir_all(stage) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty && attempt < 5 => {
                let _ = fs::remove_file(stage.join(".DS_Store"));
                thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err("staging cleanup exhausted retries".into())
}

fn is_finder_residue(stage: &Path) -> Result<bool> {
    Ok(fs::read_dir(stage)?
        .filter_map(std::result::Result::ok)
        .all(|entry| entry.file_name() == ".DS_Store"))
}

fn fetch_index(
    client: &Client,
    name: &str,
    url: &str,
    paths: &SourcePaths<'_>,
    validators: &mut BTreeMap<String, HttpValidator>,
    offline: bool,
) -> Result<()> {
    let cache = paths.cache.join(format!("{name}.gz"));
    let stage = paths.stage.join(format!("{name}.gz"));
    if offline {
        return copy_cache(&cache, &stage);
    }
    let mut request = client.get(url);
    if cache.is_file()
        && let Some(validator) = validators.get(name)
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
        return copy_cache(&cache, &stage);
    }
    if !response.status().is_success() || response.url().as_str() != url {
        return Err(format!(
            "unexpected response for {url}: {} {}",
            response.status(),
            response.url()
        )
        .into());
    }
    if response
        .content_length()
        .is_some_and(|size| size > 12_000_000)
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
    let body = response.bytes()?;
    if body.len() > 12_000_000 || body.is_empty() {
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
    validators.insert(name.to_string(), validator);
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
    let value: Value = serde_json::from_slice(&gunzip(path)?)?;
    Ok(value
        .get("commit")
        .and_then(Value::as_str)
        .ok_or("cached Padrino commit missing")?
        .to_string())
}

fn padrino_checkout(
    options: &Options,
    cache_dir: &Path,
    stage_dir: &Path,
) -> Result<Option<PathBuf>> {
    if let Some(path) = &options.padrino_checkout {
        return Ok(Some(path.canonicalize()?));
    }
    let name = "padrino-upstream.json";
    let cache = cache_dir.join(format!("{name}.gz"));
    let stage = stage_dir.join(format!("{name}.gz"));
    if options.offline {
        copy_cache(&cache, &stage)?;
        return Ok(None);
    }
    let commit = upstream_commit()?;
    if cache.is_file() && cached_padrino_commit(&cache)? == commit {
        fs::copy(&cache, &stage)?;
        eprintln!("Padrino unchanged at {commit}");
        return Ok(None);
    }
    let checkout = options.root.join(".tmp/padrino-checkout");
    run(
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
    run(
        Command::new("git")
            .arg("-C")
            .arg(&checkout)
            .args(["sparse-checkout", "set", "app/data"]),
        "Select Padrino app/data",
    )?;
    Ok(Some(checkout))
}

fn main() -> Result<()> {
    let options = options()?;
    let cache_dir = options.root.join("data/.cache/sources");
    fs::create_dir_all(&cache_dir)?;
    let stage_lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(options.root.join("data/.cache/catalog-stage.lock"))?;
    stage_lock
        .try_lock()
        .map_err(|error| format!("could not lock catalogue staging: {error}"))?;
    match options.action {
        Action::Games => return records::games(&options.root),
        Action::Collections => return records::collections(&options.root),
        Action::Build => {}
    }
    let stage = options.root.join(".tmp");
    let stage_path = stage.canonicalize().unwrap_or_else(|_| stage.clone());
    for (name, source) in [
        ("--orbit-sources", Some(options.orbit_sources.as_path())),
        ("--padrino-checkout", options.padrino_checkout.as_deref()),
    ] {
        if let Some(source) = source
            && source
                .canonicalize()
                .is_ok_and(|path| path.starts_with(&stage_path))
        {
            return Err(format!("{name} must be outside the temporary staging directory").into());
        }
    }
    let marker = stage.join(".orbit-catalog-stage");
    if stage.exists() {
        if !marker.is_file() && !is_finder_residue(&stage)? {
            return Err(format!(
                "refusing to remove unmarked staging directory: {}",
                stage.display()
            )
            .into());
        }
        remove_stage(&stage)?;
    }
    let stage_dir = stage.join("games/_sources");
    fs::create_dir_all(&stage_dir)?;
    fs::write(&marker, b"Orbit catalogue staging\n")?;
    let paths = SourcePaths {
        cache: &cache_dir,
        stage: &stage_dir,
    };
    let validator_path = options.root.join("data/.cache/source-http.json");
    let mut validators: BTreeMap<String, HttpValidator> = if validator_path.is_file() {
        serde_json::from_slice(&fs::read(&validator_path)?)?
    } else {
        BTreeMap::new()
    };
    let client = Client::builder()
        .timeout(Duration::from_secs(45))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("OrbitCatalogueStage/1.0 (public metadata)")
        .build()?;
    // These inputs are supplied by the Orbit records producer.
    for name in provider_sources::ORBIT_SNAPSHOTS {
        let file = format!("{name}.json.gz");
        let source = options.orbit_sources.join(&file);
        fs::copy(&source, stage_dir.join(&file)).map_err(|err| {
            format!(
                "prepared Orbit snapshot {}: {err}; use --orbit-sources DIR",
                source.display()
            )
        })?;
    }
    eprintln!("Fetch new catalogue indexes");
    for (name, url) in REMOTE {
        fetch_index(&client, name, url, &paths, &mut validators, options.offline)?;
    }
    if let Some(checkout) = padrino_checkout(&options, &cache_dir, &stage_dir)? {
        provider_sources::stage_padrino(&checkout, &stage_dir)?;
    }
    provider_sources::stage_atlas_dates(&stage_dir)?;
    eprintln!("Deduplicate games");
    records::games(&options.root)?;
    records::collections(&options.root)?;
    let packager = env::current_exe()?.with_file_name("orbit-catalog-packager");
    if !packager.is_file() {
        return Err(format!(
            "missing sibling packager {}; build both Rust binaries",
            packager.display()
        )
        .into());
    }
    let mut package = Command::new(packager);
    package.arg("--root").arg(&options.root);
    if !options.skip_html && !options.offline {
        package.args(["--fetch-html", "--workers", "24"]);
    }
    run(&mut package, "Build compressed Protobuf data")?;
    for entry in fs::read_dir(&stage_dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "gz") {
            fs::copy(
                &path,
                cache_dir.join(path.file_name().ok_or("snapshot name missing")?),
            )?;
        }
    }
    fs::write(validator_path, serde_json::to_vec_pretty(&validators)?)?;
    if !options.keep_stage {
        remove_stage(&stage)?;
        eprintln!("Cleaned .tmp/");
    }
    Ok(())
}

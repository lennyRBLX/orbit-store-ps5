use std::collections::{BTreeMap, HashMap, HashSet, VecDeque, hash_map::DefaultHasher};
use std::fs::{File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, CONTENT_DISPOSITION, CONTENT_TYPE, RANGE};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeKind {
    Html,
    Head,
}

#[derive(Clone, Debug)]
pub struct ProbeTask {
    pub url: String,
    pub kind: ProbeKind,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Probe {
    pub url: String,
    pub status: String,
    pub http_status: u16,
    pub fetched_at: u64,
    pub file_name: Option<String>,
    pub size_bytes: Option<u64>,
    pub version: Option<String>,
    pub extension: Option<String>,
    pub image_url: Option<String>,
    pub evidence: String,
}

pub fn host(url: &str) -> String {
    url.split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or(""))
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub fn direct_extension(value: &str) -> Option<String> {
    let path = value.split(['?', '#']).next().unwrap_or(value);
    let extension = path.rsplit_once('.')?.1.to_ascii_lowercase();
    if matches!(
        extension.as_str(),
        "pkg" | "ffpkg" | "ffpfsc" | "exfat" | "rar" | "zip" | "7z" | "gz" | "zst" | "iso"
    ) {
        Some(extension)
    } else {
        None
    }
}

pub fn read_cache(path: &Path) -> Result<HashMap<String, Probe>, String> {
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let file = File::open(path).map_err(|error| error.to_string())?;
    let mut cache = HashMap::new();
    for (line_number, line) in BufReader::new(file).lines().enumerate() {
        let line = line.map_err(|error| error.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let probe: Probe = serde_json::from_str(&line)
            .map_err(|error| format!("{}:{}: {error}", path.display(), line_number + 1))?;
        cache.insert(probe.url.clone(), probe);
    }
    Ok(cache)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

fn clean_html_text(value: &str) -> String {
    let tags = Regex::new(r"(?is)<[^>]*>").expect("valid tag regex");
    html_escape::decode_html_entities(&tags.replace_all(value, " "))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn html_title(body: &str) -> Option<String> {
    let title = Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("valid title regex");
    title
        .captures(body)
        .map(|cap| clean_html_text(&cap[1]))
        .filter(|text| !text.is_empty())
}

fn html_image(body: &str) -> Option<String> {
    let image =
        Regex::new(r#"(?is)<meta[^>]*property=["']og:image["'][^>]*content=["']([^"']+)["']"#)
            .expect("valid image regex");
    image
        .captures(body)
        .map(|cap| html_escape::decode_html_entities(&cap[1]).to_string())
        .filter(|url| url.starts_with("https://"))
}

fn size_from_html(body: &str) -> Option<u64> {
    let bytes =
        Regex::new(r#"(?i)(?:"sizeBytes"|"fileSize")\s*:\s*(\d{4,16})"#).expect("valid size regex");
    if let Some(found) = bytes
        .captures(body)
        .and_then(|cap| cap[1].parse::<u64>().ok())
    {
        return Some(found);
    }
    let hosted_file = Regex::new(r"(?i)(?:PKG|RAR|ZIP|7Z|FFPFSC|EXFAT)\s+file\s*[^0-9]{0,15}(\d+(?:[.,]\d+)?)\s*(TiB|GiB|MiB|KiB|TB|GB|MB|KB)")
        .expect("valid hosted-file size regex");
    let size = Regex::new(r"(?i)(?:file\s*size|download\s*size|<[^>]*>\s*size\s*</[^>]*>)\D{0,70}(\d+(?:[.,]\d+)?)\s*(TiB|GiB|MiB|KiB|TB|GB|MB|KB)")
        .expect("valid size regex");
    let cap = hosted_file.captures(body).or_else(|| size.captures(body))?;
    let number = cap[1].replace(',', ".").parse::<f64>().ok()?;
    let multiplier: f64 = match cap[2].to_ascii_lowercase().as_str() {
        "tib" => 1024f64.powi(4),
        "gib" => 1024f64.powi(3),
        "mib" => 1024f64.powi(2),
        "kib" => 1024f64,
        "tb" => 1000f64.powi(4),
        "gb" => 1000f64.powi(3),
        "mb" => 1000f64.powi(2),
        "kb" => 1000f64,
        _ => return None,
    };
    let result = number * multiplier;
    if result.is_finite() && result >= 1024.0 && result <= u64::MAX as f64 {
        Some(result.round() as u64)
    } else {
        None
    }
}

fn version_from_title(title: &str) -> Option<String> {
    let version =
        Regex::new(r"(?i)(?:\bv(?:er(?:sion)?)?\.?\s*|\[)(\d{1,3}(?:\.\d{1,3}){1,3})(?:\]|\b)")
            .expect("valid version regex");
    version.captures(title).map(|cap| cap[1].to_string())
}

fn filename_from_title(title: &str) -> Option<String> {
    let candidate = title
        .trim()
        .split(" | ")
        .next()
        .unwrap_or(title)
        .split(" · ")
        .next()
        .unwrap_or(title)
        .trim_start_matches("Download - ")
        .trim();
    if direct_extension(candidate).is_some() {
        Some(candidate.to_string())
    } else {
        None
    }
}

fn content_disposition(output: &str) -> Option<String> {
    let pattern = Regex::new(
        r#"(?im)^content-disposition:[^\r\n]*filename\*?=(?:UTF-8''|["']?)([^"';\r\n]+)"#,
    )
    .expect("valid disposition regex");
    let value = pattern
        .captures_iter(output)
        .last()
        .map(|cap| cap[1].trim().to_string())?;
    let decoded = html_escape::decode_html_entities(&value).to_string();
    if direct_extension(&decoded).is_some() {
        Some(decoded)
    } else {
        None
    }
}

fn probe_one(task: &ProbeTask, client: &Client) -> Probe {
    let mut probe = Probe {
        url: task.url.clone(),
        fetched_at: now_unix(),
        ..Probe::default()
    };
    let request = if task.kind == ProbeKind::Head {
        client.head(&task.url)
    } else {
        client
            .get(&task.url)
            .header(RANGE, "bytes=0-262143")
            .header(ACCEPT, "text/html")
    };
    let Ok(response) = request.send() else {
        probe.status = "network_error".into();
        return probe;
    };
    probe.http_status = response.status().as_u16();
    if !(200..300).contains(&probe.http_status) {
        probe.status = format!("http_{}", probe.http_status);
        return probe;
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let effective = response.url().to_string();
    if task.kind == ProbeKind::Head {
        if content_type.to_ascii_lowercase().contains("html") {
            probe.status = "head_returned_html".into();
            probe.evidence = "HTML response to file HEAD request".into();
        } else {
            probe.status = "ok_head".into();
            probe.file_name = response
                .headers()
                .get(CONTENT_DISPOSITION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| content_disposition(&format!("content-disposition: {value}")));
            probe.size_bytes = response.content_length().filter(|size| *size >= 1024);
            probe.evidence = "HTTP headers".into();
        }
    } else if content_type.to_ascii_lowercase().contains("html") {
        let mut body = Vec::new();
        if response.take(524_288).read_to_end(&mut body).is_err() {
            probe.status = "body_read_error".into();
            return probe;
        }
        let body = String::from_utf8_lossy(&body);
        probe.status = "ok_html".into();
        probe.image_url = html_image(&body);
        if let Some(title) = html_title(&body) {
            probe.file_name = filename_from_title(&title);
            probe.version = version_from_title(&title);
        }
        probe.size_bytes = size_from_html(&body);
        probe.extension = probe.file_name.as_deref().and_then(direct_extension);
        probe.evidence = "HTML title and labelled size".into();
    } else {
        probe.status = "non_html".into();
        probe.evidence = format!("Content-Type: {content_type}; effective URL: {effective}");
    }
    probe
}

pub fn collect(
    tasks: Vec<ProbeTask>,
    cache_path: &Path,
    fetch: bool,
    retry_failed: bool,
    limit: Option<usize>,
    workers: usize,
) -> Result<HashMap<String, Probe>, String> {
    let mut cache = read_cache(cache_path)?;
    if !fetch {
        return Ok(cache);
    }
    let limited_hosts: HashSet<_> = cache
        .values()
        .filter(|probe| {
            matches!(probe.http_status, 429 | 503)
                && now_unix().saturating_sub(probe.fetched_at) < 3600
        })
        .map(|probe| host(&probe.url))
        .collect();
    let mut by_host: BTreeMap<String, VecDeque<ProbeTask>> = BTreeMap::new();
    for task in tasks.into_iter().filter(|task| {
        if retry_failed && limited_hosts.contains(&host(&task.url)) {
            return false;
        }
        match cache.get(&task.url) {
            None => true,
            Some(probe) if retry_failed => match probe.status.as_str() {
                "network_error" | "http_0" | "body_read_error" => true,
                "host_blocked" | "http_429" | "http_503" => {
                    now_unix().saturating_sub(probe.fetched_at) >= 3600
                }
                _ => false,
            },
            _ => false,
        }
    }) {
        by_host.entry(host(&task.url)).or_default().push_back(task);
    }
    let mut pending = VecDeque::new();
    while !by_host.is_empty() && pending.len() < limit.unwrap_or(usize::MAX) {
        for queue in by_host.values_mut() {
            if let Some(task) = queue.pop_front() {
                pending.push_back(task);
                if pending.len() == limit.unwrap_or(usize::MAX) {
                    break;
                }
            }
        }
        by_host.retain(|_, queue| !queue.is_empty());
    }
    let total = pending.len();
    if total == 0 {
        return Ok(cache);
    }
    eprintln!("Fetching metadata for {total} links with {workers} workers");
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(cache_path)
        .map_err(|error| error.to_string())?;
    let queue = Arc::new(Mutex::new(pending));
    let results = Arc::new(Mutex::new(HashMap::new()));
    let writer = Arc::new(Mutex::new(file));
    let blocked = Arc::new(Mutex::new(HashSet::<String>::new()));
    let completed = Arc::new(AtomicUsize::new(0));
    let client = Client::builder()
        .user_agent("OrbitCataloguePackager/1.0 (metadata only)")
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(9))
        .redirect(reqwest::redirect::Policy::limited(3))
        .pool_idle_timeout(Duration::from_secs(90))
        .build()
        .map_err(|error| error.to_string())?;
    let mut slot_map: HashMap<String, Vec<Arc<Mutex<()>>>> = HashMap::new();
    for task in queue.lock().map_err(|error| error.to_string())?.iter() {
        slot_map
            .entry(host(&task.url))
            .or_insert_with(|| (0..8).map(|_| Arc::new(Mutex::new(()))).collect());
    }
    let slots = Arc::new(slot_map);
    let mut handles = Vec::new();
    for _ in 0..workers.max(1) {
        let queue = Arc::clone(&queue);
        let results = Arc::clone(&results);
        let writer = Arc::clone(&writer);
        let blocked = Arc::clone(&blocked);
        let completed = Arc::clone(&completed);
        let slots = Arc::clone(&slots);
        let client = client.clone();
        handles.push(thread::spawn(move || -> Result<(), String> {
            loop {
                let Some(task) = queue.lock().map_err(|error| error.to_string())?.pop_front()
                else {
                    break;
                };
                let hostname = host(&task.url);
                let mut hasher = DefaultHasher::new();
                task.url.hash(&mut hasher);
                let slot = &slots[&hostname][hasher.finish() as usize % 8];
                let _guard = slot.lock().map_err(|error| error.to_string())?;
                let skipped = blocked
                    .lock()
                    .map_err(|error| error.to_string())?
                    .contains(&hostname);
                let probe = if skipped {
                    Probe {
                        url: task.url.clone(),
                        status: "host_blocked".into(),
                        fetched_at: now_unix(),
                        ..Probe::default()
                    }
                } else {
                    probe_one(&task, &client)
                };
                if matches!(probe.http_status, 429 | 503) {
                    blocked
                        .lock()
                        .map_err(|error| error.to_string())?
                        .insert(hostname);
                }
                let line = serde_json::to_string(&probe).map_err(|error| error.to_string())?;
                {
                    let mut output = writer.lock().map_err(|error| error.to_string())?;
                    writeln!(output, "{line}").map_err(|error| error.to_string())?;
                }
                results
                    .lock()
                    .map_err(|error| error.to_string())?
                    .insert(task.url, probe);
                let count = completed.fetch_add(1, Ordering::Relaxed) + 1;
                if count.is_multiple_of(500) || count == total {
                    eprintln!("Fetched or classified {count}/{total} metadata links");
                }
            }
            Ok(())
        }));
    }
    for handle in handles {
        handle
            .join()
            .map_err(|_| "metadata worker panicked".to_string())??;
    }
    cache.extend(
        Arc::try_unwrap(results)
            .map_err(|_| "metadata cache still shared")?
            .into_inner()
            .map_err(|error| error.to_string())?,
    );
    Ok(cache)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_metadata_is_conservative() {
        assert_eq!(
            filename_from_title("Game v01.002.pkg"),
            Some("Game v01.002.pkg".into())
        );
        assert_eq!(
            filename_from_title("Game v01.002.pkg · AkiraBox"),
            Some("Game v01.002.pkg".into())
        );
        assert_eq!(filename_from_title("Download - Game - PS5 | PSPKG"), None);
        assert_eq!(
            version_from_title("Game [v01.002].pkg"),
            Some("01.002".into())
        );
        assert_eq!(
            size_from_html("<b>File Size</b>: 2.5 GiB"),
            Some(2_684_354_560)
        );
        assert_eq!(
            size_from_html("PKG file · 35.44 MB — download it"),
            Some(35_440_000)
        );
    }
}

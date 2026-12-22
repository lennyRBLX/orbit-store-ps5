use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::{Condvar, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use crate::now_unix;

use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, CONTENT_DISPOSITION, CONTENT_TYPE, RANGE};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProbeKind {
    Html,
    Head,
}

#[derive(Clone, Debug)]
pub(super) struct ProbeTask {
    pub url: String,
    pub kind: ProbeKind,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Probe {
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

pub(super) fn host(url: &str) -> String {
    url.split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or(""))
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub(super) fn direct_extension(value: &str) -> Option<String> {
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

#[derive(Default)]
struct Journal {
    cache: HashMap<String, Probe>,
    truncate_to: Option<u64>,
    needs_newline: bool,
}

fn read_cache(path: &Path) -> Result<Journal, String> {
    let mut journal = Journal::default();
    if !path.exists() {
        return Ok(journal);
    }
    let file = File::open(path).map_err(|error| error.to_string())?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut offset = 0;
    for line_number in 1.. {
        line.clear();
        if reader
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?
            == 0
        {
            break;
        }
        journal.needs_newline = !line.ends_with(b"\n");
        if !line.trim_ascii().is_empty() {
            match serde_json::from_slice::<Probe>(&line) {
                Ok(probe) => {
                    journal.cache.insert(probe.url.clone(), probe);
                }
                // An interrupted append may leave an incomplete final line.
                // Keep complete rows, repair the tail only on the next append.
                Err(error) if journal.needs_newline && error.is_eof() => {
                    journal.truncate_to = Some(offset);
                    journal.needs_newline = false;
                    break;
                }
                Err(error) => return Err(format!("{}:{line_number}: {error}", path.display())),
            }
        }
        offset += line.len() as u64;
    }
    Ok(journal)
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

pub(super) fn refresh(
    tasks: Vec<ProbeTask>,
    cache_path: &Path,
    fetch: bool,
    retry_failed: bool,
    limit: Option<usize>,
    workers: usize,
) -> Result<HashMap<String, Probe>, String> {
    let Journal {
        mut cache,
        truncate_to,
        needs_newline,
    } = read_cache(cache_path)?;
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
    let schedule = Schedule::new(by_host, limit.unwrap_or(usize::MAX));
    let total = schedule.pending;
    if total == 0 {
        return Ok(cache);
    }
    eprintln!("Fetching metadata for {total} links with {workers} workers");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(cache_path)
        .map_err(|error| error.to_string())?;
    if let Some(len) = truncate_to {
        file.set_len(len).map_err(|error| error.to_string())?;
    }
    if needs_newline {
        file.write_all(b"\n").map_err(|error| error.to_string())?;
    }
    let client = Client::builder()
        .user_agent("OrbitCataloguePackager/1.0 (metadata only)")
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(9))
        .redirect(reqwest::redirect::Policy::limited(3))
        .pool_idle_timeout(Duration::from_secs(90))
        .build()
        .map_err(|error| error.to_string())?;
    run_probes(schedule, workers, file, &mut cache, |task| {
        probe_one(task, &client)
    })?;
    Ok(cache)
}

#[derive(Default)]
struct HostJobs {
    pending: VecDeque<ProbeTask>,
    active: HashSet<String>,
    blocked: bool,
}

struct Schedule {
    hosts: Vec<HostJobs>,
    order: VecDeque<usize>,
    pending: usize,
}

impl Schedule {
    fn new(by_host: BTreeMap<String, VecDeque<ProbeTask>>, limit: usize) -> Self {
        let mut hosts: Vec<_> = (0..by_host.len()).map(|_| HostJobs::default()).collect();
        let mut queues: VecDeque<_> = by_host.into_values().enumerate().collect();
        let mut pending = 0;
        // Apply the limit in the original sorted host rotation, before
        // workers compete for available capacity.
        while pending < limit {
            let Some((id, mut queue)) = queues.pop_front() else {
                break;
            };
            if let Some(task) = queue.pop_front() {
                hosts[id].pending.push_back(task);
                pending += 1;
            }
            if !queue.is_empty() {
                queues.push_back((id, queue));
            }
        }
        let order = (0..hosts.len())
            .filter(|&id| !hosts[id].pending.is_empty())
            .collect();
        Self {
            hosts,
            order,
            pending,
        }
    }

    fn next_ready(&mut self) -> Option<(usize, ProbeTask, bool)> {
        for _ in 0..self.order.len() {
            let id = self.order.pop_front()?;
            let host = &mut self.hosts[id];
            if host.active.len() < 8
                && let Some(pos) = host
                    .pending
                    .iter()
                    .position(|task| !host.active.contains(&task.url))
            {
                let task = host.pending.remove(pos).unwrap();
                host.active.insert(task.url.clone());
                self.pending -= 1;
                if !host.pending.is_empty() {
                    self.order.push_back(id);
                }
                return Some((id, task, host.blocked));
            }
            self.order.push_back(id);
        }
        None
    }

    fn finish(&mut self, id: usize, probe: &Probe) {
        let host = &mut self.hosts[id];
        host.blocked |= matches!(probe.http_status, 429 | 503);
        host.active.remove(&probe.url);
    }
}

fn run_probes(
    schedule: Schedule,
    workers: usize,
    output: impl Write,
    cache: &mut HashMap<String, Probe>,
    fetch: impl Fn(&ProbeTask) -> Probe + Sync,
) -> Result<(), String> {
    let total = schedule.pending;
    let workers = workers.max(1).min(total);
    let schedule = Mutex::new(schedule);
    let ready = Condvar::new();
    let cancel = || {
        schedule.lock().unwrap_or_else(|e| e.into_inner()).pending = 0;
        ready.notify_all();
    };
    let claim = || {
        let mut jobs = schedule.lock().unwrap();
        while jobs.pending > 0 {
            if let Some(task) = jobs.next_ready() {
                if jobs.pending == 0 {
                    ready.notify_all();
                }
                return Some(task);
            }
            jobs = ready.wait(jobs).unwrap();
        }
        None
    };
    let produce = |sender: mpsc::SyncSender<Probe>| {
        while let Some((id, task, blocked)) = claim() {
            let probe = if blocked {
                Probe {
                    url: task.url,
                    status: "host_blocked".into(),
                    fetched_at: now_unix(),
                    ..Probe::default()
                }
            } else {
                fetch(&task)
            };
            schedule.lock().unwrap().finish(id, &probe);
            ready.notify_one();
            if sender.send(probe).is_err() {
                break;
            }
        }
    };
    thread::scope(|scope| {
        let (sender, receiver) = mpsc::sync_channel(workers);
        let mut handles = Vec::new();
        for _ in 0..workers {
            let sender = sender.clone();
            let produce = &produce;
            handles.push(scope.spawn(move || {
                // A panic must also wake workers waiting on this host.
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| produce(sender)))
                    .is_err()
                {
                    cancel();
                    return Err("metadata worker panicked".to_string());
                }
                Ok(())
            }));
        }
        drop(sender);
        let mut result = write_probes(receiver, output, cache, total).map_err(|e| e.to_string());
        // The receiver is dropped on writer failure, releasing blocked senders.
        cancel();
        for handle in handles {
            result = result.and(
                handle
                    .join()
                    .unwrap_or_else(|_| Err("metadata worker panicked".into())),
            );
        }
        result
    })
}

fn write_probes(
    results: mpsc::Receiver<Probe>,
    output: impl Write,
    cache: &mut HashMap<String, Probe>,
    total: usize,
) -> std::io::Result<()> {
    let mut output = BufWriter::new(output);
    let mut line = Vec::new();
    let mut count = 0usize;
    let mut dirty = false;
    loop {
        let probe = match results.recv_timeout(Duration::from_secs(1)) {
            Ok(probe) => probe,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if dirty {
                    output.flush()?;
                    dirty = false;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        line.clear();
        serde_json::to_writer(&mut line, &probe)?;
        line.push(b'\n');
        output.write_all(&line)?;
        dirty = true;
        cache.insert(probe.url.clone(), probe);
        count += 1;
        if count.is_multiple_of(32) {
            output.flush()?;
            dirty = false;
        }
        if count.is_multiple_of(500) || count == total {
            eprintln!("Fetched or classified {count}/{total} metadata links");
        }
    }
    output.flush()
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

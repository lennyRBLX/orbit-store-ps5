use super::{
    insight_feeds, insight_page_data,
    insights::{Provider, Row},
};
use crate::{
    Result,
    io::{read_json, save_json, sha256_hex},
    now_unix,
};
use chrono::DateTime;
use flate2::read::MultiGzDecoder;
use reqwest::{
    StatusCode, Url,
    blocking::{Client, RequestBuilder},
    header::{
        ACCEPT, ACCEPT_ENCODING, CONTENT_ENCODING, HeaderValue, LOCATION, ORIGIN, REFERER,
        RETRY_AFTER,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const MAX_PAGE: u64 = 4 * 1024 * 1024;
const DAY: u64 = 24 * 60 * 60;
const METACRITIC_PARSER_VERSION: u32 = 7;
const HLTB_ORIGIN: &str = "https://howlongtobeat.com";
const HLTB_SITE_SEARCH_URL: &str = "https://howlongtobeat.com/api/search/site";

fn provider_index(provider: Provider) -> usize {
    match provider {
        Provider::Metacritic => 0,
        Provider::HowLongToBeat => 1,
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InsightLookups {
    providers: Vec<Provider>,
    #[serde(default = "default_limit")]
    request_limit: usize,
    #[serde(default)]
    how_long_to_beat_ids: BTreeMap<String, u32>,
    how_long_to_beat_search: Option<PlaytimeSearch>,
    #[serde(skip)]
    pub(crate) game_order: Vec<String>,
    #[serde(skip)]
    pub(crate) game_order_path: Option<PathBuf>,
    #[serde(skip)]
    pub(crate) update_game_ids: Option<std::collections::BTreeSet<String>>,
}

#[derive(Clone, Deserialize)]
#[serde(try_from = "PlaytimeSearchConfig")]
struct PlaytimeSearch {
    url: Url,
    token_env: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlaytimeSearchConfig {
    url: Option<String>,
    url_env: Option<String>,
    bearer_token_env: Option<String>,
    site_token_env: Option<String>,
}

impl TryFrom<PlaytimeSearchConfig> for PlaytimeSearch {
    type Error = String;

    fn try_from(config: PlaytimeSearchConfig) -> std::result::Result<Self, Self::Error> {
        let endpoint = match (config.url, config.url_env) {
            (Some(url), None) => url,
            (None, Some(name)) => env::var(&name)
                .ok()
                .filter(|url| !url.trim().is_empty())
                .ok_or_else(|| format!("set {name} to the HowLongToBeat search URL"))?,
            _ => return Err("howLongToBeatSearch requires exactly one of url or urlEnv".into()),
        };
        let url = Url::parse(&endpoint).map_err(|_| "invalid HowLongToBeat search URL")?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.query_pairs().any(|(key, _)| key == "q")
        {
            return Err("HowLongToBeat search requires an HTTPS URL without credentials, fragments, or a q parameter".into());
        }
        let token_env = match (url.as_str() == HLTB_SITE_SEARCH_URL, config.site_token_env, config.bearer_token_env) {
            (true, Some(name), None) if !name.trim().is_empty() => Some(name),
            (true, _, _) => return Err("HowLongToBeat site search requires siteTokenEnv as its only authentication setting".into()),
            (false, Some(_), _) => return Err("siteTokenEnv requires the HowLongToBeat site search URL".into()),
            (false, None, bearer_token_env) => bearer_token_env,
        };
        Ok(Self { url, token_env })
    }
}

fn default_limit() -> usize {
    200
}

impl InsightLookups {
    pub fn for_catalogue_update() -> Self {
        Self {
            providers: vec![Provider::Metacritic, Provider::HowLongToBeat],
            request_limit: default_limit(),
            how_long_to_beat_ids: BTreeMap::new(),
            how_long_to_beat_search: None,
            game_order: Vec::new(),
            game_order_path: None,
            update_game_ids: None,
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let settings: Self = serde_json::from_value(read_json(path)?)?;
        if settings.providers.is_empty() {
            return Err("insight lookups need at least one provider".into());
        }
        if settings.how_long_to_beat_ids.values().any(|&id| id == 0) {
            return Err("HowLongToBeat game IDs must be positive".into());
        }
        Ok(settings)
    }

    pub(crate) fn uses(&self, provider: Provider) -> bool {
        self.providers.contains(&provider)
    }

    pub(crate) fn how_long_to_beat_id(&self, game_id: &str) -> Option<u32> {
        self.how_long_to_beat_ids
            .get(game_id)
            .copied()
            .or(match game_id {
                // The pinned snapshot predates this remake.
                "assassins-creed-black-flag-resynced" => Some(185_013),
                _ => None,
            })
    }

    pub fn load_game_order(&mut self, path: &Path, stage_dir: &Path) -> Result<()> {
        let order = crate::enrichment_ids::resume_order(path, stage_dir)?;
        self.set_game_order(order, path.to_path_buf());
        Ok(())
    }

    pub fn set_game_order(&mut self, game_order: Vec<String>, path: PathBuf) {
        self.game_order = game_order;
        self.game_order_path = Some(path);
    }
}

pub(crate) enum GamePage<'a> {
    Metacritic(&'a str),
    HowLongToBeat(u32),
    HowLongToBeatSearch(Url, Option<&'a str>),
    HowLongToBeatSiteSearch {
        title: &'a str,
        token: Option<&'a str>,
    },
}

fn site_search_body(title: &str) -> Value {
    let include_all = json!({"mode": "include", "values": []});
    json!({
        "searchType": "games",
        "searchTerms": title.trim().split(' ').collect::<Vec<_>>(),
        "searchPage": 1,
        "size": 20,
        "searchOptions": {
            "games": {
                "userId": 0,
                "platform": include_all,
                "sortCategory": "popular",
                "rangeCategory": "main",
                "rangeTime": {"min": null, "max": null},
                "gameplay": {"perspective": include_all, "flow": include_all, "genre": include_all},
                "year": include_all,
                "modifier": ""
            },
            "users": {"sortCategory": "postcount"},
            "lists": {"sortCategory": "follows"},
            "filter": "",
            "sort": 0,
            "randomizer": 0
        },
        "useCache": true
    })
}

impl GamePage<'_> {
    fn provider(&self) -> Provider {
        match self {
            Self::Metacritic(_) => Provider::Metacritic,
            Self::HowLongToBeat(_)
            | Self::HowLongToBeatSearch(..)
            | Self::HowLongToBeatSiteSearch { .. } => Provider::HowLongToBeat,
        }
    }

    fn request(&self, client: &Client) -> Result<RequestBuilder> {
        Ok(match self {
            Self::Metacritic(slug) => {
                client.get(format!("https://www.metacritic.com/game/{slug}/"))
            }
            Self::HowLongToBeat(id) => client.get(format!("{HLTB_ORIGIN}/game/{id}")),
            Self::HowLongToBeatSearch(url, None) => client.get(url.clone()),
            Self::HowLongToBeatSearch(url, Some(token)) => {
                client.get(url.clone()).bearer_auth(token)
            }
            Self::HowLongToBeatSiteSearch { title, token } => {
                let mut token =
                    HeaderValue::from_str(token.ok_or("missing HowLongToBeat site token")?)
                        .map_err(|_| "invalid HowLongToBeat site token header")?;
                token.set_sensitive(true);
                let mut referer = Url::parse(HLTB_ORIGIN)?;
                referer.query_pairs_mut().append_pair("q", title);
                client
                    .post(HLTB_SITE_SEARCH_URL)
                    .header(ACCEPT, "*/*")
                    .header(ACCEPT_ENCODING, "gzip")
                    .header(ORIGIN, HLTB_ORIGIN)
                    .header(REFERER, referer.as_str())
                    .header("x-auth-token", token)
                    .json(&site_search_body(title))
            }
        })
    }

    fn parse(&self, body: &str, response_url: &Url) -> Result<Vec<Row>> {
        match self {
            Self::Metacritic(_) => {
                let slug = response_url
                    .path()
                    .strip_prefix("/game/")
                    .and_then(|path| path.split('/').next())
                    .filter(|slug| {
                        !slug.is_empty()
                            && slug.bytes().all(|ch| {
                                ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-'
                            })
                    })
                    .ok_or("Metacritic redirect has no valid game slug")?;
                insight_page_data::metacritic(body, slug)
            }
            Self::HowLongToBeat(id) => insight_page_data::how_long_to_beat(body, *id),
            Self::HowLongToBeatSearch(..) => insight_feeds::playtime_search(body.as_bytes()),
            Self::HowLongToBeatSiteSearch { .. } => {
                insight_feeds::playtime_site_search(body.as_bytes())
            }
        }
    }

    fn read_result(&self, body: impl Read, gzip: bool, response_url: &Url) -> Result<Vec<Row>> {
        let mut bytes = Vec::new();
        let mut body = body.take(MAX_PAGE + 1);
        if gzip {
            MultiGzDecoder::new(body)
                .take(MAX_PAGE + 1)
                .read_to_end(&mut bytes)?;
        } else {
            body.read_to_end(&mut bytes)?;
        }
        if bytes.len() as u64 > MAX_PAGE {
            return Err("game page exceeds 4 MiB".into());
        }
        self.parse(std::str::from_utf8(&bytes)?, response_url)
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct PageResult {
    checked: u64,
    pub rows: Vec<Row>,
    #[serde(default)]
    parser_version: u32,
}

impl PageResult {
    pub(crate) fn read(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        // Older caches accepted duplicate fields (last value wins), even
        // when an earlier occurrence had the wrong type.
        let mut page: Self = serde_json::from_slice(&bytes)
            .or_else(|_| serde_json::from_value(serde_json::from_slice::<Value>(&bytes)?))?;
        // Decoding directly can leave spare row slots in every retained candidate.
        page.rows.shrink_to_fit();
        Ok(page)
    }

    pub(crate) fn checked_timestamp(&self) -> u64 {
        self.checked
    }

    pub(crate) fn checked_at(&self) -> String {
        DateTime::from_timestamp(self.checked as i64, 0)
            .map(|date| date.date_naive().to_string())
            .unwrap_or_default()
    }

    fn fresh(&self, provider: Provider, now: u64) -> bool {
        let days = if self.rows.iter().any(|row| row.record.is_some()) {
            30
        } else if provider == Provider::Metacritic && !self.rows.is_empty() {
            // A verified listing can gain its first Metascore as reviews arrive.
            1
        } else {
            7
        };
        now.checked_sub(self.checked)
            .is_some_and(|age| age < days * DAY)
    }
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderState {
    eligible_games: usize,
    requests: usize,
    request_limit_skips: usize,
    cached: usize,
    candidate_reuses: usize,
    errors: usize,
    #[serde(skip)]
    consecutive_errors: usize,
    #[serde(skip)]
    stopped: bool,
    #[serde(skip)]
    search_stopped: bool,
    #[serde(skip)]
    last_request: Option<Instant>,
}

pub(crate) struct PageFetcher {
    client: Option<Client>,
    cache: PathBuf,
    states: [ProviderState; 2],
    limit: usize,
    playtime_search: Option<PlaytimeSearch>,
}

impl PageFetcher {
    pub(crate) fn new(root: &Path, settings: &InsightLookups, offline: bool) -> Result<Self> {
        let client = (!offline && settings.request_limit > 0)
            .then(|| {
                Client::builder()
                    .https_only(true)
                    .redirect(reqwest::redirect::Policy::custom(|attempt| {
                        let Some(origin) = attempt.previous().first() else {
                            return attempt.stop();
                        };
                        if origin.as_str() == HLTB_SITE_SEARCH_URL {
                            return attempt.stop();
                        }
                        let target = attempt.url();
                        let host_ok = match origin.host_str() {
                            Some("www.metacritic.com" | "metacritic.com") => matches!(
                                target.host_str(),
                                Some("www.metacritic.com" | "metacritic.com")
                            ),
                            Some("howlongtobeat.com") => {
                                target.host_str() == Some("howlongtobeat.com")
                            }
                            _ => false,
                        };
                        if attempt.previous().len() < 4
                            && target.scheme() == "https"
                            && target.username().is_empty()
                            && target.password().is_none()
                            && target.port().is_none()
                            && target.path().starts_with("/game/")
                            && host_ok
                        {
                            attempt.follow()
                        } else {
                            attempt.stop()
                        }
                    }))
                    .timeout(Duration::from_secs(20))
                    .user_agent("OrbitCatalogueStage/1.0 (game metadata)")
                    .build()
            })
            .transpose()?;
        let cache = root.join("data/.cache/insight-pages");
        let mut states: [ProviderState; 2] = Default::default();
        for (index, provider) in [Provider::Metacritic, Provider::HowLongToBeat]
            .into_iter()
            .enumerate()
        {
            let pause = read_json(&cache.join(format!("{}-retry.json", provider.field())))
                .ok()
                .and_then(|value| value.as_u64());
            if settings.uses(provider) && pause.is_some_and(|until| until > now_unix()) {
                states[index].stopped = true;
                eprintln!(
                    "{} lookups paused by Retry-After; using cached results",
                    provider.field()
                );
            }
        }
        Ok(Self {
            client,
            cache,
            states,
            limit: settings.request_limit,
            playtime_search: settings.how_long_to_beat_search.clone(),
        })
    }

    pub(crate) fn stats(&self) -> Value {
        json!({ "metacritic": self.states[0], "howLongToBeat": self.states[1] })
    }

    pub(crate) fn count_eligible_game(&mut self, provider: Provider) {
        self.states[provider_index(provider)].eligible_games += 1;
    }

    pub(crate) fn can_search_playtime(&self) -> bool {
        self.playtime_search.is_some()
    }

    pub(crate) fn search_playtime(&mut self, title: &str) -> Result<Option<PageResult>> {
        let Some(search) = &self.playtime_search else {
            return Ok(None);
        };
        let site_search = search.url.as_str() == HLTB_SITE_SEARCH_URL;
        let token_env = search.token_env.as_deref();
        let token = token_env.and_then(|name| env::var(name).ok());
        let token = token.as_deref().filter(|token| !token.trim().is_empty());
        if self.client.is_some()
            && let Some(name) = token_env
            && token.is_none()
            && !self.states[1].search_stopped
        {
            eprintln!(
                "HowLongToBeat search token is missing from {name}; using cached search results"
            );
            self.states[1].search_stopped = true;
        }
        let page = if site_search {
            GamePage::HowLongToBeatSiteSearch { title, token }
        } else {
            let mut url = search.url.clone();
            url.query_pairs_mut().append_pair("q", title);
            GamePage::HowLongToBeatSearch(url, token)
        };
        self.lookup(page)
    }

    pub(crate) fn playtime_candidate<'a>(
        &mut self,
        pages: &'a mut HashMap<u32, Option<PageResult>>,
        id: u32,
    ) -> Result<Option<&'a PageResult>> {
        use std::collections::hash_map::Entry;
        let result = match pages.entry(id) {
            Entry::Occupied(entry) => {
                self.states[provider_index(Provider::HowLongToBeat)].candidate_reuses += 1;
                entry.into_mut()
            }
            Entry::Vacant(entry) => entry.insert(self.lookup(GamePage::HowLongToBeat(id))?),
        };
        Ok(result.as_ref())
    }

    pub(crate) fn lookup(&mut self, page: GamePage<'_>) -> Result<Option<PageResult>> {
        let provider = page.provider();
        let site_search = matches!(page, GamePage::HowLongToBeatSiteSearch { .. });
        let searching = site_search || matches!(page, GamePage::HowLongToBeatSearch(..));
        let path = match &page {
            GamePage::Metacritic(slug) => {
                if slug.is_empty()
                    || !slug
                        .bytes()
                        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
                {
                    return Err("invalid Metacritic game slug".into());
                }
                self.cache.join(format!("metacritic-{slug}.json"))
            }
            GamePage::HowLongToBeat(id) => self.cache.join(format!("howlongtobeat-{id}.json")),
            GamePage::HowLongToBeatSearch(url, _) => self.cache.join(format!(
                "hltb-search-{}.json",
                sha256_hex(url.as_str().as_bytes())
            )),
            GamePage::HowLongToBeatSiteSearch { title, .. } => self.cache.join(format!(
                "hltb-site-search-{}.json",
                sha256_hex(site_search_body(title).to_string().as_bytes())
            )),
        };
        let cached = PageResult::read(&path).ok();
        let state = &mut self.states[provider_index(provider)];
        let client = self
            .client
            .as_ref()
            .filter(|_| !(state.stopped || searching && state.search_stopped));
        let current_cache = cached.as_ref().is_some_and(|result| {
            result.fresh(provider, now_unix())
                && (provider != Provider::Metacritic
                    || result.parser_version >= METACRITIC_PARSER_VERSION)
        });
        if client.is_some() && state.requests >= self.limit && !current_cache {
            state.request_limit_skips += 1;
        }
        let Some(client) = client.filter(|_| state.requests < self.limit && !current_cache) else {
            state.cached += usize::from(cached.is_some());
            return Ok(cached);
        };
        if let Some(last) = state.last_request {
            thread::sleep(Duration::from_secs(1).saturating_sub(last.elapsed()));
        }
        state.last_request = Some(Instant::now());
        state.requests += 1;
        let response = page
            .request(client)
            .and_then(|request| request.send().map_err(|error| error.without_url().into()));
        let service_error = response
            .as_ref()
            .map_or(true, |response| response.status().is_server_error());
        let got = match response {
            Ok(response) if !searching && response.status() == StatusCode::NOT_FOUND => {
                Ok(Vec::new())
            }
            Ok(response) if response.status().is_success() => {
                let response_url = response.url().clone();
                let gzip = site_search
                    && response
                        .headers()
                        .get(CONTENT_ENCODING)
                        .is_some_and(|encoding| encoding.as_bytes().eq_ignore_ascii_case(b"gzip"));
                let parsed = page.read_result(response, gzip, &response_url);
                if let Ok(rows) = &parsed
                    && !searching
                {
                    eprintln!(
                        "{} fetch succeeded: {} ({} platform row(s))",
                        provider.field(),
                        response_url,
                        rows.len()
                    );
                }
                parsed
            }
            Ok(response) => {
                let status = response.status();
                let stop = matches!(
                    status,
                    StatusCode::UNAUTHORIZED
                        | StatusCode::FORBIDDEN
                        | StatusCode::TOO_MANY_REQUESTS
                );
                if searching {
                    state.search_stopped |= stop;
                } else {
                    state.stopped |= stop;
                }
                if status == StatusCode::TOO_MANY_REQUESTS && !searching {
                    let wait = response
                        .headers()
                        .get(RETRY_AFTER)
                        .and_then(|value| value.to_str().ok());
                    let until = wait
                        .and_then(|value| {
                            value
                                .parse::<u64>()
                                .ok()
                                .map(|seconds| now_unix().saturating_add(seconds))
                                .or_else(|| {
                                    DateTime::parse_from_rfc2822(value)
                                        .ok()
                                        .and_then(|date| u64::try_from(date.timestamp()).ok())
                                })
                        })
                        .unwrap_or_else(|| now_unix() + 60);
                    fs::create_dir_all(&self.cache)?;
                    save_json(
                        &self.cache.join(format!("{}-retry.json", provider.field())),
                        &json!(until),
                    )?;
                }
                if status.is_redirection() && !searching {
                    let location = response
                        .headers()
                        .get(LOCATION)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("missing Location header");
                    Err(format!("HTTP {status}: redirect to {location} was not followed").into())
                } else {
                    Err(format!("HTTP {status}").into())
                }
            }
            Err(error) => Err(error),
        };
        match got {
            Ok(rows) => {
                state.consecutive_errors = 0;
                let result = PageResult {
                    checked: now_unix(),
                    rows,
                    parser_version: if provider == Provider::Metacritic {
                        METACRITIC_PARSER_VERSION
                    } else {
                        0
                    },
                };
                fs::create_dir_all(&self.cache)?;
                save_json(&path, &serde_json::to_value(&result)?)?;
                Ok(Some(result))
            }
            Err(error) => {
                state.errors += 1;
                if searching {
                    state.search_stopped = true;
                    eprintln!("HowLongToBeat search failed: {error}; using cached search results");
                    state.cached += usize::from(cached.is_some());
                    return Ok(cached);
                }
                // A single unparseable or unsupported page should not prevent
                // later verified titles from being fetched. Only consecutive
                // service or transport failures trigger the provider pause.
                state.consecutive_errors = if service_error {
                    state.consecutive_errors + 1
                } else {
                    0
                };
                state.stopped |= state.consecutive_errors >= 3;
                if state.errors == 1 || state.stopped {
                    let suffix = if state.stopped {
                        "; using cached results for the rest of this run"
                    } else {
                        ""
                    };
                    eprintln!("{} lookup failed: {error}{suffix}", provider.field());
                }
                state.cached += usize::from(cached.is_some());
                Ok(cached)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unscored_metacritic_listings_expire_after_one_day() {
        let checked = 2_000_000_000;
        let provider = Provider::Metacritic;
        let url = Url::parse("https://www.metacritic.com/game/example-adventure/").unwrap();
        let mut page = PageResult {
            checked,
            rows: Vec::new(),
            parser_version: METACRITIC_PARSER_VERSION,
        };
        assert!(page.fresh(provider, checked + 6 * DAY));
        assert!(!page.fresh(provider, checked + 7 * DAY));

        let html = r#"<script id="__NUXT_DATA__">[
            {"type":1,"slug":2,"title":3,"platforms":4},
            "game-title","example-adventure","Example Adventure",[5],
            {"name":6,"criticScoreSummary":7},"PC",{"score":8},"tbd"
        ]</script>"#;
        page.rows = GamePage::Metacritic("example-adventure")
            .parse(html, &url)
            .unwrap();
        assert_eq!(page.rows.len(), 1);
        assert!(page.rows[0].record.is_none());
        assert!(page.fresh(provider, checked + DAY - 1));
        assert!(!page.fresh(provider, checked + DAY));
        assert!(page.fresh(Provider::HowLongToBeat, checked + 6 * DAY));

        page.rows = GamePage::Metacritic("example-adventure")
            .parse(&html.replace("\"tbd\"", "69"), &url)
            .unwrap();
        assert_eq!(page.rows[0].record.as_ref().unwrap()["score"], 69);
        assert!(page.fresh(provider, checked + 29 * DAY));
        assert!(!page.fresh(provider, checked + 30 * DAY));
    }

    #[test]
    fn playtime_search_parses_ids_without_unverified_times() {
        let url = Url::parse("https://example.org/search").unwrap();
        let search = GamePage::HowLongToBeatSearch(url.clone(), None);
        for body in [
            r#"{"games":[{"id":42,"title":"Example Adventure","platforms":["PC"],"releaseYear":2026,"mainMinutes":999}]}"#,
            r#"{"items":[{"id":42,"name":"Example Adventure","platforms":["PC"],"release_year":2026,"main_story_hours":999}]}"#,
        ] {
            let rows = search.parse(body, &url).unwrap();
            assert_eq!(rows.len(), 1);
            let row = &rows[0];
            assert_eq!(row.identity, Some(42));
            assert_eq!(row.title, "Example Adventure");
            assert_eq!(row.year, Some(2026));
            assert_eq!(row.platforms, ["pc"]);
            assert!(row.record.is_none());
        }
    }

    #[test]
    fn site_search_builds_authenticated_json_post() {
        let settings: InsightLookups =
            serde_json::from_str(include_str!("../../lookups/howlongtobeat.json")).unwrap();
        let search = settings.how_long_to_beat_search.unwrap();
        assert_eq!(search.url.as_str(), HLTB_SITE_SEARCH_URL);
        assert_eq!(search.token_env.as_deref(), Some("HLTB_SEARCH_TOKEN"));

        let page = GamePage::HowLongToBeatSiteSearch {
            title: "Example:  Adventure & Co.",
            token: Some("fixture-token"),
        };
        let request = page.request(&Client::new()).unwrap().build().unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(request.url().as_str(), HLTB_SITE_SEARCH_URL);
        let headers = request.headers();
        assert_eq!(headers["x-auth-token"], "fixture-token");
        assert!(headers["x-auth-token"].is_sensitive());
        assert_eq!(headers[ORIGIN], HLTB_ORIGIN);
        assert_eq!(headers["content-type"], "application/json");
        assert_eq!(headers[ACCEPT_ENCODING], "gzip");
        let referer = Url::parse(headers[REFERER].to_str().unwrap()).unwrap();
        assert_eq!(
            referer.query_pairs().next().unwrap().1,
            "Example:  Adventure & Co."
        );
        let body: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(
            body["searchTerms"],
            json!(["Example:", "", "Adventure", "&", "Co."])
        );
        assert_eq!(body["searchType"], "games");
        assert_eq!(body["searchPage"], 1);
        assert_eq!(body["size"], 20);
        assert_eq!(body["searchOptions"]["games"]["sortCategory"], "popular");
        assert_eq!(body["useCache"], true);
    }

    #[test]
    fn site_search_reads_gzip_candidates_without_playtimes() {
        use std::io::Write;

        let fixture = br#"{"data":[
            {"game_id":42,"game_name":"Example Adventure","profile_platform":"PC, PlayStation 5, Xbox One","release_world":2026,"comp_main":1234},
            {"game_id":43,"game_name":"Undated Adventure","profile_platform":"PC","release_world":0},
            {"game_id":44,"game_name":"Unsupported Adventure","profile_platform":"Xbox One"}
        ]}"#;
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(fixture).unwrap();
        let compressed = gzip.finish().unwrap();
        let page = GamePage::HowLongToBeatSiteSearch {
            title: "Example Adventure",
            token: None,
        };
        let url = Url::parse(HLTB_SITE_SEARCH_URL).unwrap();
        let rows = page.read_result(compressed.as_slice(), true, &url).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].identity, Some(42));
        assert_eq!(rows[0].title, "Example Adventure");
        assert_eq!(rows[0].platforms, ["pc", "ps5"]);
        assert_eq!(rows[0].year, Some(2026));
        assert!(rows[0].record.is_none());
        assert_eq!(rows[1].year, None);
    }
}

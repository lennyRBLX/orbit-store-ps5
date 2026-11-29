#!/usr/bin/env python3
"""Find a PSPKG PS5 game, choose a download link, and print its provider URL."""

import argparse
from dataclasses import dataclass
from difflib import SequenceMatcher
from html.parser import HTMLParser
import json
import re
import subprocess
import sys
import time
from http.cookiejar import LoadError, MozillaCookieJar
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlencode, urljoin, urlsplit
from urllib.request import HTTPCookieProcessor, HTTPRedirectHandler, Request, build_opener


INDEX_URL = "https://pspkg.com/ps5/ps5-games-list"
GAME_PATH = re.compile(r"/ps5/(?!download-)[a-z0-9][a-z0-9-]*-\d+\.html\Z")
CSRF_TOKEN = re.compile(r"\b(?:var|let|const)\s+CSRF_TOKEN\s*=\s*['\"]([A-Za-z0-9_-]{1,128})['\"]")
USER_AGENT = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Safari/605.1.15"


@dataclass(frozen=True)
class Game:
    title: str
    url: str

    @property
    def download_page(self):
        return self.url.replace("/ps5/", "/ps5/download-", 1)

    @property
    def game_id(self):
        return re.search(r"-(\d+)\.html\Z", self.url).group(1)


@dataclass(frozen=True)
class DownloadLink:
    url: str
    edition: str
    label: str


class CatalogParser(HTMLParser):
    """Read the same gl-t rows used by Orbit's PSPKG index scanner."""

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.games = []
        self._url = None
        self._anchor_text = []
        self._title_text = []
        self._in_title = False

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag == "a" and self._url is None:
            url = urljoin(INDEX_URL, attrs.get("href", ""))
            parts = urlsplit(url)
            if parts.scheme == "https" and parts.hostname in ("pspkg.com", "www.pspkg.com") and \
                    not parts.query and not parts.fragment and GAME_PATH.fullmatch(parts.path):
                self._url = "https://pspkg.com" + parts.path
                self._anchor_text = []
                self._title_text = []
        elif self._url and tag == "span" and "gl-t" in attrs.get("class", "").split():
            self._in_title = True

    def handle_data(self, data):
        if self._url:
            self._anchor_text.append(data)
            if self._in_title:
                self._title_text.append(data)

    def handle_endtag(self, tag):
        if tag == "span":
            self._in_title = False
        elif tag == "a" and self._url:
            title = " ".join("".join(self._title_text or self._anchor_text).split())
            if not self._title_text:
                title = re.sub(r"^\d+\s+|\s+\d{4}/\d{2}/\d{2}$", "", title)
            if title:
                self.games.append(Game(title, self._url))
            self._url = None


def search_games(name, opener, limit=25):
    request = Request(INDEX_URL, headers={"User-Agent": USER_AGENT, "Accept": "text/html"})
    with opener.open(request, timeout=25) as response:
        if response.url != INDEX_URL:
            raise ValueError("PSPKG redirected the games list")
        html = response.read(4_000_001)
    if len(html) > 4_000_000:
        raise ValueError("PSPKG games list is unexpectedly large")
    catalog = CatalogParser()
    catalog.feed(html.decode("utf-8", "replace"))
    if not catalog.games:
        raise ValueError("PSPKG games list has no recognizable game rows")
    query = " ".join(name.casefold().split())
    matches = []
    seen = set()
    for game in catalog.games:
        if game.url in seen:
            continue
        seen.add(game.url)
        title = game.title.casefold()
        if title == query:
            score = (0, 0)
        elif title.startswith(query):
            score = (1, len(title) - len(query))
        elif query in title:
            score = (2, title.index(query))
        elif all(word in title for word in query.split()):
            score = (3, len(title))
        else:
            similarity = SequenceMatcher(None, query, title).ratio()
            if similarity < 0.55:
                continue
            score = (4, -similarity)
        matches.append((score, game))
    matches.sort(key=lambda item: (item[0], item[1].title.casefold()))
    if matches and matches[0][0][0] < 4:
        matches = [item for item in matches if item[0][0] < 4]
    return [game for _, game in matches[:limit]]


def choose(items, heading, describe):
    if not items:
        raise ValueError(f"no {heading.lower()}")
    print(f"\n{heading}:", file=sys.stderr)
    for index, item in enumerate(items, 1):
        print(f"  {index}. {describe(item)}", file=sys.stderr)
    if len(items) == 1:
        print("  (one result; selected automatically)", file=sys.stderr)
        return items[0]
    while True:
        print(f"Select 1-{len(items)} (or q to quit): ", end="", file=sys.stderr, flush=True)
        answer = input().strip()
        if answer.lower() in ("q", "quit"):
            raise KeyboardInterrupt
        if answer.isdecimal() and 1 <= int(answer) <= len(items):
            return items[int(answer) - 1]
        print("Enter a number from the list.", file=sys.stderr)


def validated_links(rows, game):
    links = []
    seen = set()
    for row in rows:
        if not isinstance(row, dict) or not isinstance(row.get("url"), str):
            continue
        url = row["url"]
        parts = urlsplit(url)
        if (parts.scheme, parts.netloc, parts.path) == ("https", "pspkg.com", "/ps5/download.php"):
            query = parse_qs(parts.query)
            if query.get("game_id") != [game.game_id] or \
                    not all(len(query.get(key, [])) == 1 and query[key][0].isdecimal()
                            for key in ("edition_id", "link_id")):
                continue
        elif parts.scheme != "https" or not parts.hostname or \
                parts.hostname == "pspkg.com" or parts.hostname.endswith(".pspkg.com"):
            continue
        if url in seen:
            continue
        seen.add(url)
        links.append(DownloadLink(url, str(row.get("edition", "")).strip(),
                                  str(row.get("label", "")).strip()))
    return links


class SafariSession:
    """Run requests in Safari's verified tab so its cookies remain in Safari.

    Safari stores and resends cf_clearance and PHPSESSID. Report-To is a
    response reporting header, not a credential to replay with requests.
    """

    def __init__(self, page):
        self.page = page

    def open(self):
        if sys.platform != "darwin":
            raise RuntimeError("interactive verification currently requires Safari on macOS")
        try:
            subprocess.run(["open", "-a", "Safari", self.page], check=True)
        except subprocess.CalledProcessError:
            raise RuntimeError("Could not open the PSPKG download page in Safari") from None

    def evaluate(self, javascript):
        script = ("tell application \"Safari\"\n"
                  "if (count of windows) is 0 then return \"\"\n"
                  "set browserTab to current tab of front window\n"
                  f"if URL of browserTab does not start with {json.dumps(self.page)} then return \"\"\n"
                  f"return (do JavaScript {json.dumps(javascript)} in browserTab)\n"
                  "end tell\n")
        try:
            result = subprocess.run(["osascript", "-"], input=script, text=True,
                                    capture_output=True, timeout=10)
        except subprocess.TimeoutExpired:
            raise RuntimeError(
                "Safari did not respond to Apple Events; check macOS Automation permission "
                "and Safari's Develop > Allow JavaScript from Apple Events setting"
            ) from None
        if result.returncode:
            detail = result.stderr.strip()
            if "JavaScript" in detail or "javascript" in detail:
                raise RuntimeError("Safari must allow JavaScript from Apple Events (Develop menu). " + detail)
            raise RuntimeError("Could not read the Safari tab: " + detail)
        return result.stdout.strip()

    def links(self, game):
        javascript = """(function(){return JSON.stringify(Array.from(document.querySelectorAll('.dpx-edition-body a[href]')).map(function(a){var e=a.closest('.dpx-edition');var href=a.href;if(href.includes('/download.php?')&&!/[?&]browser_type=/.test(href))href+='&browser_type='+encodeURIComponent(localStorage.getItem('browser_type')||'other');return {url:href,edition:e&&e.querySelector('.dpx-edition-title')?e.querySelector('.dpx-edition-title').textContent.trim():'',label:a.textContent.trim()};}));})()"""
        raw = self.evaluate(javascript)
        return validated_links(json.loads(raw), game) if raw else []

    def wait_for_links(self, game, seconds):
        print(f"Opening {game.download_page}", file=sys.stderr)
        print("Complete the PSPKG check in Safari and keep that tab selected. "
              "Waiting for the download links...", file=sys.stderr)
        self.open()
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            links = self.links(game)
            if links:
                return links
            time.sleep(2)
        raise TimeoutError("PSPKG links were not revealed in Safari; finish the check and rerun")

    def resolve(self, url, seconds=30):
        key = "__pspkg_resolve_" + str(time.monotonic_ns())
        javascript = r"""(function(){var key=__KEY__;var url=__URL__;window[key]={state:'pending'};(async function(){var get=await fetch(url,{credentials:'same-origin'});if(!get.ok||new URL(get.url).pathname!='/ps5/download.php')throw Error('Resolver GET did not return download.php (verification may have expired)');var html=await get.text();var match=html.match(/\b(?:var|let|const)\s+CSRF_TOKEN\s*=\s*['"]([A-Za-z0-9_-]{1,128})['"]/);if(!match)throw Error('Resolver GET contained no CSRF_TOKEN');var timer=html.match(/\bvar\s+TOTAL\s*=\s*(\d+)\s*;/);var waitMs=timer?Math.min(30000,(Number(timer[1])+1.5)*1000):6500;await new Promise(function(done){setTimeout(done,waitMs)});var post=await fetch(url,{method:'POST',credentials:'same-origin',referrer:url,headers:{'Content-Type':'application/x-www-form-urlencoded'},body:new URLSearchParams({csrf:match[1],dl_action:'resolve'})});if(!post.ok||!(post.headers.get('content-type')||'').includes('application/json'))throw Error('Resolver POST HTTP '+post.status+' ('+(post.headers.get('content-type')||'unknown content type')+')');var data=await post.json();if(data.success!==true||typeof data.url!=='string'||!data.url)throw Error(data.error||('Resolver POST failed: HTTP '+post.status));window[key]={state:'done',url:data.url};})().catch(function(e){window[key]={state:'error',message:String(e.message||e)};});return 'started';})()""".replace("__KEY__", json.dumps(key)).replace("__URL__", json.dumps(url))
        if self.evaluate(javascript) != "started":
            raise RuntimeError("Could not start resolution in Safari")
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            raw = self.evaluate(f"JSON.stringify(window[{json.dumps(key)}] || {{state:'pending'}})")
            if raw:
                result = json.loads(raw)
                if result.get("state") == "done":
                    provider = result["url"]
                    if urlsplit(provider).scheme not in ("http", "https") or not urlsplit(provider).hostname:
                        raise ValueError("PSPKG returned an invalid provider URL")
                    self.evaluate(f"delete window[{json.dumps(key)}]; 'cleared'")
                    return provider
                if result.get("state") == "error":
                    raise ValueError(result.get("message", "PSPKG resolution failed"))
            time.sleep(1)
        raise TimeoutError("PSPKG did not finish resolving the selected link")


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def resolver_url(value):
    url = urlsplit(value)
    if (url.scheme, url.netloc, url.path) != ("https", "pspkg.com", "/ps5/download.php") or not url.query:
        raise argparse.ArgumentTypeError("expected an https://pspkg.com/ps5/download.php?... URL")
    return value


def recorded_resolvers(path):
    with open(path, encoding="utf-8-sig") as capture:
        entries = json.load(capture)["log"]["entries"]
    requests = {}
    for entry in entries:
        request = entry["request"]
        url = request["url"]
        parts = urlsplit(url)
        if request["method"] != "POST" or (parts.scheme, parts.netloc, parts.path) != (
            "https", "pspkg.com", "/ps5/download.php"
        ):
            continue
        form = parse_qs(request.get("postData", {}).get("text", ""))
        if form.get("dl_action") != ["resolve"]:
            continue
        # Reuse the browser's request metadata. urllib handles framing and
        # negotiates identity encoding. Session credentials stay in the HAR.
        names = {"accept", "accept-language", "content-type", "origin", "priority",
                 "referer", "sec-fetch-dest", "sec-fetch-mode", "sec-fetch-site", "user-agent"}
        requests[url] = {h["name"]: h["value"] for h in request["headers"]
                         if h["name"].lower() in names}
    if not requests:
        raise ValueError("HAR contains no PSPKG resolver POST")
    return requests


def resolve(opener, url, headers=None):
    """Resolve a supplied URL with an exported cookie jar and fresh CSRF token."""
    get_headers = {key: value for key, value in (headers or {}).items()
                   if key.lower() in ("user-agent", "accept-language", "referer")}
    get_headers.setdefault("User-Agent", USER_AGENT)
    try:
        with opener.open(Request(url, headers=get_headers), timeout=20) as response:
            html = response.read(1_000_000).decode("utf-8", "replace")
    except HTTPError as error:
        if error.code in (301, 302, 303, 307, 308, 403):
            raise ValueError("PSPKG verification is missing or expired") from None
        raise
    match = CSRF_TOKEN.search(html)
    if not match:
        raise ValueError("resolver GET contained no CSRF_TOKEN; verify in the browser first")
    timer = re.search(r"\bvar\s+TOTAL\s*=\s*(\d+)\s*;", html)
    time.sleep(min(30, int(timer.group(1)) + 1.5) if timer else 6.5)
    body = urlencode({"csrf": match.group(1), "dl_action": "resolve"}).encode("ascii")
    post_headers = {"User-Agent": USER_AGENT, "Accept": "application/json", "Referer": url,
                    "Content-Type": "application/x-www-form-urlencoded"}
    post_headers.update(headers or {})
    try:
        with opener.open(Request(url, data=body, headers=post_headers), timeout=20) as response:
            result = json.load(response)
    except HTTPError as error:
        if error.headers.get_content_type() == "application/json":
            with error:
                try:
                    payload = json.load(error)
                except (ValueError, UnicodeDecodeError):
                    payload = {}
            raise ValueError(f"HTTP {error.code}: {payload.get('error') or error.reason}") from None
        raise ValueError(f"HTTP {error.code}: PSPKG verification may have expired") from None
    except (UnicodeDecodeError, json.JSONDecodeError):
        raise ValueError("resolver POST did not return JSON") from None
    if not isinstance(result, dict) or result.get("success") is not True or not result.get("url"):
        raise ValueError(str(result.get("error", "missing successful provider URL")) if isinstance(result, dict)
                         else "resolver POST did not return a JSON object")
    provider = result["url"]
    if not isinstance(provider, str) or urlsplit(provider).scheme not in ("http", "https") or \
            not urlsplit(provider).hostname:
        raise ValueError("PSPKG returned an invalid provider URL")
    return provider


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog="For game-name mode, enable Safari Develop > Allow JavaScript from Apple Events.")
    parser.add_argument("game_or_url", nargs="*", help="PS5 game name, or full PSPKG resolver URL(s)")
    parser.add_argument("--wait-seconds", type=int, default=300,
                        help="time to wait for Safari verification (default: 300)")
    parser.add_argument("--cookie-jar", help="Netscape cookie file for direct URL mode")
    parser.add_argument("--har", help="resolver URLs and non-cookie headers from a browser HAR")
    args = parser.parse_args(argv)
    if args.wait_seconds < 1:
        parser.error("--wait-seconds must be positive")
    try:
        recorded = recorded_resolvers(args.har) if args.har else {}
        values = args.game_or_url or list(recorded)
        if not values:
            parser.error("supply a game name, resolver URL, or --har")
        direct = all(value.startswith("https://pspkg.com/ps5/download.php?") for value in values)
        if direct:
            urls = [resolver_url(value) for value in values]
            cookies = MozillaCookieJar()
            if args.cookie_jar:
                cookies.load(args.cookie_jar, ignore_discard=True)
            opener = build_opener(NoRedirect(), HTTPCookieProcessor(cookies))
            failed = False
            for url in urls:
                try:
                    print(resolve(opener, url, recorded.get(url)))
                except (HTTPError, URLError, OSError, ValueError) as error:
                    print(f"{url}: {error}", file=sys.stderr)
                    failed = True
            return int(failed)
        if args.har or args.cookie_jar:
            parser.error("--har and --cookie-jar apply only to direct resolver URLs")
        if any("://" in value for value in values):
            parser.error("supply a game name or valid PSPKG resolver URL(s)")
        games = search_games(" ".join(values), build_opener())
        game = choose(games, "Matching games", lambda item: f"{item.title} — {item.url}")
        session = SafariSession(game.download_page)
        links = session.wait_for_links(game, args.wait_seconds)
        link = choose(links, "Download links", lambda item: " — ".join(
            part for part in (item.edition, item.label, item.url) if part))
        provider = session.resolve(link.url) if urlsplit(link.url).hostname == "pspkg.com" else link.url
        print(provider)
        return 0
    except (HTTPError, URLError, OSError, ValueError, RuntimeError, TimeoutError,
            LoadError, KeyError, TypeError) as error:
        print(f"pspkg_resolve: {error}", file=sys.stderr)
        return 1
    except (KeyboardInterrupt, EOFError):
        print("Cancelled.", file=sys.stderr)
        return 130


if __name__ == "__main__":
    sys.exit(main())

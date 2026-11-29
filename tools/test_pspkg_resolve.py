"""Focused tests for PSPKG catalog parsing and resolver requests."""

import io
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs

sys.path.insert(0, str(Path(__file__).parent))
import pspkg_resolve as pspkg


GAME = pspkg.Game("Grand Theft Auto VI (GTA 6)",
                  "https://pspkg.com/ps5/grand-theft-auto-vi-14552.html")
LINK = ("https://pspkg.com/ps5/download.php?game_id=14552"
        "&edition_id=29403&link_id=86505&browser_type=other")


class Response(io.BytesIO):
    def __init__(self, body, url=""):
        super().__init__(body.encode())
        self.url = url


class FakeOpener:
    def __init__(self, responses):
        self.responses = iter(responses)
        self.requests = []

    def open(self, request, timeout):
        self.requests.append(request)
        return next(self.responses)


class PspkgTests(unittest.TestCase):
    def test_catalog_search_uses_orbit_index_rows(self):
        html = """
          <a href="/ps5/grand-theft-auto-vi-14552.html">
            2 <span class="gl-t">Grand Theft Auto VI (GTA 6)</span> 2026/11/25
          </a>
          <a href="/ps5/download-grand-theft-auto-vi-14552.html">
            <span class="gl-t">Download</span>
          </a>
          <a href="https://elsewhere.example/ps5/fake-99.html">Other</a>
        """
        opener = FakeOpener([Response(html, pspkg.INDEX_URL)])
        matches = pspkg.search_games("Grand Theft Auto VI", opener)
        self.assertEqual(matches, [GAME])
        self.assertEqual(matches[0].download_page,
                         "https://pspkg.com/ps5/download-grand-theft-auto-vi-14552.html")

    def test_links_are_bound_to_selected_game(self):
        rows = [
            {"url": LINK, "edition": "Direct PKG", "label": "Vikingfile"},
            {"url": LINK, "edition": "duplicate"},
            {"url": LINK.replace("game_id=14552", "game_id=14553")},
            {"url": "https://vikingfile.com/f/example", "label": "Mirror"},
        ]
        links = pspkg.validated_links(rows, GAME)
        self.assertEqual([link.url for link in links], [LINK, "https://vikingfile.com/f/example"])
        self.assertEqual(links[0].edition, "Direct PKG")

    def test_resolve_gets_fresh_csrf_then_posts_in_same_session(self):
        opener = FakeOpener([
            Response("<script>var CSRF_TOKEN = 'fresh_123'; var TOTAL = 5;</script>"),
            Response(json.dumps({"success": True, "url": "https://vikingfile.com/f/example"})),
        ])
        with patch.object(pspkg.time, "sleep") as sleep:
            provider = pspkg.resolve(opener, LINK)
        sleep.assert_called_once_with(6.5)
        self.assertEqual(provider, "https://vikingfile.com/f/example")
        self.assertEqual([req.get_method() for req in opener.requests], ["GET", "POST"])
        self.assertEqual(parse_qs(opener.requests[1].data.decode()),
                         {"csrf": ["fresh_123"], "dl_action": ["resolve"]})

    def test_safari_resolution_keeps_requests_in_browser(self):
        session = pspkg.SafariSession(GAME.download_page)
        scripts = []

        def evaluate(script):
            scripts.append(script)
            if len(scripts) == 1:
                return "started"
            if len(scripts) == 2:
                return '{"state":"done","url":"https://vikingfile.com/f/example"}'
            return "cleared"

        session.evaluate = evaluate
        self.assertEqual(session.resolve(LINK), "https://vikingfile.com/f/example")
        self.assertIn("credentials:'same-origin'", scripts[0])
        self.assertIn("method:'POST'", scripts[0])
        self.assertIn("referrer:url", scripts[0])
        self.assertIn("waitMs", scripts[0])
        self.assertIn("CSRF_TOKEN", scripts[0])
        self.assertIn(LINK, scripts[0])

    def test_safari_link_reader_applies_pspkg_browser_type(self):
        session = pspkg.SafariSession(GAME.download_page)
        scripts = []

        def evaluate(script):
            scripts.append(script)
            return json.dumps([{"url": LINK, "edition": "Direct PKG", "label": "Vikingfile"}])

        session.evaluate = evaluate
        self.assertEqual(session.links(GAME)[0].url, LINK)
        self.assertIn("browser_type", scripts[0])

    def test_game_name_cli_prints_only_selected_provider_to_stdout(self):
        output = io.StringIO()
        with patch.object(pspkg, "search_games", return_value=[GAME]), \
                patch.object(pspkg.SafariSession, "wait_for_links",
                             return_value=[pspkg.DownloadLink(LINK, "Direct PKG", "Vikingfile")]), \
                patch.object(pspkg.SafariSession, "resolve",
                             return_value="https://vikingfile.com/f/example"), \
                patch("sys.stdout", output):
            self.assertEqual(pspkg.main(["Grand", "Theft", "Auto", "VI"]), 0)
        self.assertEqual(output.getvalue(), "https://vikingfile.com/f/example\n")


if __name__ == "__main__":
    unittest.main()

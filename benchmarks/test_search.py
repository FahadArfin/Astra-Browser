"""Offline regression checks for the deterministic search workload."""

from threading import Lock
from types import SimpleNamespace
import unittest
from unittest.mock import Mock
from urllib.parse import urlsplit

import runner


class SearchTests(unittest.TestCase):
    def setUp(self):
        self.args = runner.parse_args(["--scenarios", "search"])
        # Register with the production fixture router without binding a socket.
        self.fixtures = runner.Fixtures.__new__(runner.Fixtures)
        self.fixtures.http = SimpleNamespace(server_port=51000)
        self.fixtures.lock = Lock()
        self.fixtures.routes = {}

    def test_search_routes_one_results_page_with_matching_native_caption(self):
        scenario = runner.SCENARIOS["search"]
        urls, media = runner.fixture_urls(self.args, self.fixtures, scenario, "trial")
        self.assertEqual(len(urls), 1)
        self.assertEqual(media, [])
        page = self.fixtures.routes[urlsplit(urls[0]).path].decode("utf-8")
        caption = runner.fixture_caption(urls[0])
        self.assertIn(f"<title>{caption}</title>", page)
        self.assertIn('value="Browser performance"', page)
        self.assertIn('role="status">6 results', page)
        self.assertEqual(page.count("<article>"), 6)
        self.assertIn("event('loaded'", page)
        job = Mock()
        job.owned_title.return_value = f"{caption} - Edge"
        self.assertEqual(runner.title_fixture(job, 100, self.fixtures, urls), urls[0])

    def test_search_recipe_and_startup_fixture_are_scoped(self):
        _, search_recipe = runner.condition(self.args, runner.SCENARIOS["search"], {})
        self.assertEqual(search_recipe["fixture_tabs"], 1)
        self.assertEqual(search_recipe["search_fixture"], "local-results-v1")
        for name in ("cold-start", "warm-start", "memory-recovery"):
            with self.subTest(name=name):
                scenario = runner.SCENARIOS[name]
                _, recipe = runner.condition(self.args, scenario, {})
                urls, _ = runner.fixture_urls(self.args, self.fixtures, scenario, name)
                self.assertNotIn("search_fixture", recipe)
                self.assertTrue(urls[0].endswith("/search-0"))


if __name__ == "__main__":
    unittest.main()

"""Unit tests for scripts/ci/check-kiri-node-ctl.py."""

from __future__ import annotations

import http.client
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest import mock
import urllib.error

SCRIPT = Path(__file__).resolve().with_name("check-kiri-node-ctl.py")
SPEC = importlib.util.spec_from_file_location("check_kiri_node_ctl", SCRIPT)
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)

OLD_REV = "598d6e68180287d304412ee1c4b5f972c159d32b"
NEW_REV = "33fcf8a997320856ecc2039f3c9f39ac5cbe65ec"
AHEAD_REV = "c13bed4000000000000000000000000000000001"


class CheckKiriNodeCtlTests(unittest.TestCase):
    def test_real_repo_pin_matches_cargo_lock(self) -> None:
        root = Path(__file__).resolve().parents[2]
        pin = MOD.verify_local_pin(root)
        self.assertEqual(pin["repo"], "libracoder/kiri-linux")
        self.assertEqual(len(pin["pinned_rev"]), 40)
        self.assertIn("kiri-node-ctl", pin["locked_crates"])
        self.assertIn("kiri-hive-compose", pin["locked_crates"])

    def test_parse_pinned_dep_handles_both_field_orders(self) -> None:
        a = f'kiri-node-ctl = {{ git = "https://github.com/libracoder/kiri-linux", rev = "{NEW_REV}" }}\n'
        b = f'kiri-node-ctl = {{ rev = "{NEW_REV}", git = "https://github.com/libracoder/kiri-linux.git" }}\n'
        self.assertEqual(MOD.parse_pinned_dep(a), ("https://github.com/libracoder/kiri-linux", NEW_REV))
        self.assertEqual(MOD.parse_pinned_dep(b), ("https://github.com/libracoder/kiri-linux.git", NEW_REV))
        self.assertEqual(MOD.parse_github_repo("https://github.com/libracoder/kiri-linux.git"), "libracoder/kiri-linux")

    def test_verify_local_pin_rejects_lock_mismatch(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "crates" / "kiri").mkdir(parents=True)
            (root / "crates" / "kiri" / "Cargo.toml").write_text(
                f'kiri-node-ctl = {{ git = "https://github.com/libracoder/kiri-linux", rev = "{NEW_REV}" }}\n',
                encoding="utf-8",
            )
            (root / "Cargo.lock").write_text(
                "[[package]]\n"
                'name = "kiri-node-ctl"\n'
                'version = "0.4.0-alpha.2"\n'
                f'source = "git+https://github.com/libracoder/kiri-linux?rev={OLD_REV}#{OLD_REV}"\n',
                encoding="utf-8",
            )
            with self.assertRaises(MOD.CheckError):
                MOD.verify_local_pin(root)

    def _pin(self, rev: str) -> dict[str, object]:
        return {
            "git_url": "https://github.com/libracoder/kiri-linux",
            "repo": "libracoder/kiri-linux",
            "pinned_rev": rev,
            "locked_version": "0.4.0-alpha.2",
            "locked_crates": ["kiri-node-ctl"],
        }

    def test_exact_match_passes_without_compare_call(self) -> None:
        calls: list[str] = []

        def fake_fetch(url: str, _token: str | None) -> object:
            calls.append(url)
            if "/releases?" in url:
                return [
                    {"tag_name": "v9.9.9-draft", "draft": True, "prerelease": False},
                    {"tag_name": "v0.4.0-alpha.3", "draft": False, "prerelease": True},
                ]
            if url.endswith("/commits/v0.4.0-alpha.3"):
                return {"sha": NEW_REV}
            raise AssertionError(f"unexpected URL {url}")

        res = MOD.evaluate_freshness(self._pin(NEW_REV), "https://api.github.com", fetcher=fake_fetch)
        self.assertTrue(res["up_to_date"])
        self.assertEqual(res["latest_tag"], "v0.4.0-alpha.3")
        self.assertEqual(len(calls), 2)

    def test_pinned_ahead_of_release_passes(self) -> None:
        def fake_fetch(url: str, _token: str | None) -> object:
            if "/releases?" in url:
                return [{"tag_name": "v0.4.0-alpha.3", "draft": False, "prerelease": True}]
            if url.endswith("/commits/v0.4.0-alpha.3"):
                return {"sha": NEW_REV}
            if f"/compare/{AHEAD_REV}...{NEW_REV}" in url:
                return {"status": "behind", "files": [{"filename": "crates/kiri-node-ctl/src/lib.rs"}]}
            raise AssertionError(f"unexpected URL {url}")

        res = MOD.evaluate_freshness(self._pin(AHEAD_REV), "https://api.github.com", fetcher=fake_fetch)
        self.assertTrue(res["up_to_date"])

    def test_non_client_release_passes(self) -> None:
        def fake_fetch(url: str, _token: str | None) -> object:
            if "/releases?" in url:
                return [{"tag_name": "v0.4.0-alpha.4", "draft": False, "prerelease": True}]
            if url.endswith("/commits/v0.4.0-alpha.4"):
                return {"sha": NEW_REV}
            if f"/compare/{OLD_REV}...{NEW_REV}" in url:
                return {
                    "status": "ahead",
                    "files": [
                        {"filename": "crates/kiri-initd/src/main.rs"},
                        {"filename": "iso/grub.cfg"},
                    ],
                }
            raise AssertionError(f"unexpected URL {url}")

        res = MOD.evaluate_freshness(self._pin(OLD_REV), "https://api.github.com", fetcher=fake_fetch)
        self.assertTrue(res["up_to_date"])
        self.assertEqual(res["client_files_changed"], [])

    def test_client_crate_change_fails_with_file_list(self) -> None:
        def fake_fetch(url: str, _token: str | None) -> object:
            if "/releases?" in url:
                return [{"tag_name": "v0.4.0-alpha.3", "draft": False, "prerelease": True}]
            if url.endswith("/commits/v0.4.0-alpha.3"):
                return {"sha": NEW_REV}
            if f"/compare/{OLD_REV}...{NEW_REV}" in url:
                return {
                    "status": "ahead",
                    "files": [
                        {"filename": "crates/kiri-initd/src/main.rs"},
                        {"filename": "crates/kiri-node-ctl/src/deploy_cli.rs"},
                        {"filename": "crates/kiri-hive-proto/src/lib.rs"},
                    ],
                }
            raise AssertionError(f"unexpected URL {url}")

        res = MOD.evaluate_freshness(self._pin(OLD_REV), "https://api.github.com", fetcher=fake_fetch)
        self.assertFalse(res["up_to_date"])
        self.assertEqual(
            res["client_files_changed"],
            [
                "crates/kiri-hive-proto/src/lib.rs",
                "crates/kiri-node-ctl/src/deploy_cli.rs",
            ],
        )

    def test_rename_out_of_client_crate_is_detected(self) -> None:
        def fake_fetch(url: str, _token: str | None) -> object:
            if "/releases?" in url:
                return [{"tag_name": "v0.4.0-alpha.4", "draft": False, "prerelease": True}]
            if url.endswith("/commits/v0.4.0-alpha.4"):
                return {"sha": NEW_REV}
            if f"/compare/{OLD_REV}...{NEW_REV}" in url:
                return {
                    "status": "ahead",
                    "files": [
                        {
                            "filename": "crates/kiri-initd/src/moved.rs",
                            "previous_filename": "crates/kiri-node-ctl/src/moved.rs",
                        }
                    ],
                }
            raise AssertionError(f"unexpected URL {url}")

        res = MOD.evaluate_freshness(self._pin(OLD_REV), "https://api.github.com", fetcher=fake_fetch)
        self.assertFalse(res["up_to_date"])
        self.assertEqual(res["client_files_changed"], ["crates/kiri-node-ctl/src/moved.rs"])

    def test_malformed_compare_status_or_files_raises_check_error(self) -> None:
        for bad_cmp in (
            {"status": "unknown", "files": []},
            {"status": "ahead"},
            {"status": "ahead", "files": "not-a-list"},
            {"status": "ahead", "files": [{"status": "modified"}]},
        ):
            def fake_fetch(url: str, _token: str | None, payload=bad_cmp) -> object:
                if "/releases?" in url:
                    return [{"tag_name": "v0.4.0-alpha.4", "draft": False, "prerelease": True}]
                if url.endswith("/commits/v0.4.0-alpha.4"):
                    return {"sha": NEW_REV}
                if f"/compare/{OLD_REV}...{NEW_REV}" in url:
                    return payload
                raise AssertionError(f"unexpected URL {url}")

            with self.assertRaises(MOD.CheckError):
                MOD.evaluate_freshness(self._pin(OLD_REV), "https://api.github.com", fetcher=fake_fetch)

    def test_stable_only_paginates_past_prereleases(self) -> None:
        pages_seen: list[str] = []

        def fake_fetch(url: str, _token: str | None) -> object:
            if url.endswith("&page=1"):
                pages_seen.append("page=1")
                return [
                    {"tag_name": f"v0.5.0-alpha.{i}", "draft": False, "prerelease": True}
                    for i in range(100)
                ]
            if url.endswith("&page=2"):
                pages_seen.append("page=2")
                return [
                    {"tag_name": "v0.4.0", "draft": False, "prerelease": False},
                ]
            if url.endswith("/commits/v0.4.0"):
                return {"sha": NEW_REV}
            raise AssertionError(f"unexpected URL {url}")

        res = MOD.evaluate_freshness(
            self._pin(NEW_REV),
            "https://api.github.com",
            stable_only=True,
            fetcher=fake_fetch,
        )
        self.assertTrue(res["up_to_date"])
        self.assertEqual(res["latest_tag"], "v0.4.0")
        self.assertEqual(pages_seen, ["page=1", "page=2"])

    def test_truncated_compare_fails_closed(self) -> None:
        def fake_fetch(url: str, _token: str | None) -> object:
            if "/releases?" in url:
                return [{"tag_name": "v0.4.0-alpha.9", "draft": False, "prerelease": False}]
            if url.endswith("/commits/v0.4.0-alpha.9"):
                return {"sha": NEW_REV}
            if f"/compare/{OLD_REV}...{NEW_REV}" in url:
                return {
                    "status": "ahead",
                    "files": [{"filename": f"iso/file-{i}.txt"} for i in range(300)],
                }
            raise AssertionError(f"unexpected URL {url}")

        res = MOD.evaluate_freshness(self._pin(OLD_REV), "https://api.github.com", fetcher=fake_fetch)
        self.assertFalse(res["up_to_date"])
        self.assertIn("300-file API cap", res["reason"])


    def test_github_get_json_wraps_incomplete_read_and_error_body_read_failure(self) -> None:
        class TruncatedResp:
            def __enter__(self):
                return self

            def __exit__(self, *_args):
                return False

            def read(self):
                raise http.client.IncompleteRead(b"partial")

        with mock.patch("urllib.request.urlopen", return_value=TruncatedResp()):
            with self.assertRaises(MOD.CheckError):
                MOD.github_get_json("https://api.github.com/repos/libracoder/kiri-linux/releases")

        class BrokenErrorBody:
            def read(self):
                raise TimeoutError("timed out reading 503 body")

            def close(self):
                pass

        err = urllib.error.HTTPError(
            "https://api.github.com/repos/libracoder/kiri-linux/releases",
            503,
            "Service Unavailable",
            {},
            BrokenErrorBody(),
        )
        with mock.patch("urllib.request.urlopen", side_effect=err):
            with self.assertRaises(MOD.CheckError) as ctx:
                MOD.github_get_json("https://api.github.com/repos/libracoder/kiri-linux/releases")
            self.assertIn("503", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()

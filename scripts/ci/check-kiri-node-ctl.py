#!/usr/bin/env python3
"""Check that embedded `kiri-node-ctl` is up to date with `libracoder/kiri-linux`.

Reads the pinned `kiri-node-ctl` git revision from `crates/kiri/Cargo.toml`,
verifies `Cargo.lock` matches it, and checks the latest non-draft release of
`libracoder/kiri-linux` on GitHub. Fails only when the latest release changes
one of the five embedded client crates:

- crates/kiri-node-ctl/
- crates/kiri-node-proto/
- crates/kiri-node-config/
- crates/kiri-hive-compose/
- crates/kiri-hive-proto/

Intended for release gates and scheduled/tag workflows rather than per-PR CI,
so unrelated `kiri-linux` changes never break open pull requests in `kiri`.
"""

from __future__ import annotations

import argparse
import http.client
import json
import os
from pathlib import Path
import re
import sys
import urllib.error
import urllib.parse
import urllib.request

CLIENT_CRATE_PREFIXES = (
    "crates/kiri-node-ctl/",
    "crates/kiri-node-proto/",
    "crates/kiri-node-config/",
    "crates/kiri-hive-compose/",
    "crates/kiri-hive-proto/",
)

# GitHub's compare API caps `files` at 300 entries; treat >= 300 as truncated.
COMPARE_FILES_LIMIT = 300

CARGO_TOML_DEP_RE = re.compile(
    r'^\s*kiri-node-ctl\s*=\s*\{[^}]*git\s*=\s*"([^"]+)"[^}]*rev\s*=\s*"([0-9a-fA-F]{40})"[^}]*\}',
    re.MULTILINE,
)

CARGO_TOML_DEP_REV_FIRST_RE = re.compile(
    r'^\s*kiri-node-ctl\s*=\s*\{[^}]*rev\s*=\s*"([0-9a-fA-F]{40})"[^}]*git\s*=\s*"([^"]+)"[^}]*\}',
    re.MULTILINE,
)

GITHUB_URL_RE = re.compile(r"^https://github\.com/([^/]+/[^/.]+?)(?:\.git)?/?$")


class CheckError(RuntimeError):
    """Raised when the pin cannot be parsed or verified."""


def parse_pinned_dep(cargo_toml: str) -> tuple[str, str]:
    """Return `(git_url, rev)` for `kiri-node-ctl` from `crates/kiri/Cargo.toml`."""
    m = CARGO_TOML_DEP_RE.search(cargo_toml)
    if m:
        return m.group(1), m.group(2).lower()
    m = CARGO_TOML_DEP_REV_FIRST_RE.search(cargo_toml)
    if m:
        return m.group(2), m.group(1).lower()
    raise CheckError("could not find pinned `kiri-node-ctl` git dependency with 40-char rev in crates/kiri/Cargo.toml")


def parse_github_repo(git_url: str) -> str:
    """Extract `owner/repo` from a GitHub HTTPS URL."""
    m = GITHUB_URL_RE.match(git_url.strip())
    if not m:
        raise CheckError(f"unsupported git URL for kiri-node-ctl: {git_url!r}")
    return m.group(1)


def parse_locked_packages(cargo_lock: str, git_url: str) -> list[tuple[str, str, str]]:
    """Return `[(name, version, rev)]` for all `Cargo.lock` entries from `git_url`."""
    base = git_url.rstrip("/")
    if base.endswith(".git"):
        base = base[:-4]
    prefix_plain = f"git+{base}?"
    prefix_git = f"git+{base}.git?"

    found: list[tuple[str, str, str]] = []
    name: str | None = None
    version: str | None = None
    source: str | None = None

    def flush() -> None:
        nonlocal name, version, source
        if name and version and source and (source.startswith(prefix_plain) or source.startswith(prefix_git)):
            if "#" in source:
                rev = source.rsplit("#", 1)[1].lower()
                found.append((name, version, rev))
        name = version = source = None

    for raw in cargo_lock.splitlines():
        line = raw.strip()
        if line == "[[package]]":
            flush()
        elif line.startswith("name = "):
            name = line[len("name = ") :].strip().strip('"')
        elif line.startswith("version = "):
            version = line[len("version = ") :].strip().strip('"')
        elif line.startswith("source = "):
            source = line[len("source = ") :].strip().strip('"')
    flush()
    return found


def verify_local_pin(repo_root: Path) -> dict[str, object]:
    """Read and cross-check `crates/kiri/Cargo.toml` against `Cargo.lock`."""
    toml_path = repo_root / "crates" / "kiri" / "Cargo.toml"
    lock_path = repo_root / "Cargo.lock"
    if not toml_path.is_file():
        raise CheckError(f"missing {toml_path}")
    if not lock_path.is_file():
        raise CheckError(f"missing {lock_path}")

    git_url, pinned_rev = parse_pinned_dep(toml_path.read_text(encoding="utf-8"))
    gh_repo = parse_github_repo(git_url)
    locked = parse_locked_packages(lock_path.read_text(encoding="utf-8"), git_url)
    if not locked:
        raise CheckError(f"Cargo.lock has no git packages from {git_url}")

    mismatched = [(n, v, r) for (n, v, r) in locked if r != pinned_rev]
    if mismatched:
        raise CheckError(
            f"Cargo.lock rev mismatch against crates/kiri/Cargo.toml ({pinned_rev}): {mismatched}"
        )

    ctl_versions = [v for (n, v, _) in locked if n == "kiri-node-ctl"]
    if not ctl_versions:
        raise CheckError("Cargo.lock is missing package `kiri-node-ctl`")

    return {
        "git_url": git_url,
        "repo": gh_repo,
        "pinned_rev": pinned_rev,
        "locked_version": ctl_versions[0],
        "locked_crates": sorted(n for (n, _, _) in locked),
    }


def github_get_json(url: str, token: str | None = None, timeout: int = 20) -> object:
    """Fetch JSON from GitHub REST API using stdlib urllib."""
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "kiri-node-ctl-freshness-check",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as exc:
        try:
            body = exc.read().decode("utf-8", errors="replace")[:300]
        except (OSError, http.client.HTTPException) as read_exc:
            body = f"<failed reading error body: {read_exc}>"
        raise CheckError(f"GitHub API {exc.code} for {url}: {body}") from exc
    except (
        urllib.error.URLError,
        http.client.HTTPException,
        TimeoutError,
        OSError,
        UnicodeDecodeError,
        json.JSONDecodeError,
    ) as exc:
        raise CheckError(f"GitHub API request failed for {url}: {exc}") from exc


def select_latest_release(releases: list[dict[str, object]], stable_only: bool = False) -> dict[str, object] | None:
    """Select the newest published release in `releases` (or `None` if not on this page)."""
    for rel in releases:
        if not isinstance(rel, dict):
            continue
        if rel.get("draft"):
            continue
        if stable_only and rel.get("prerelease"):
            continue
        tag = rel.get("tag_name")
        if isinstance(tag, str) and tag:
            return rel
    return None


def fetch_latest_release(
    api: str,
    repo: str,
    token: str | None,
    stable_only: bool,
    fetcher,
    max_pages: int = 10,
    per_page: int = 100,
) -> dict[str, object]:
    """Paginate `/releases` until an eligible non-draft release is found."""
    for page in range(1, max_pages + 1):
        releases = fetcher(f"{api}/repos/{repo}/releases?per_page={per_page}&page={page}", token)
        if not isinstance(releases, list):
            raise CheckError(f"unexpected releases payload from {repo}")
        found = select_latest_release(releases, stable_only=stable_only)
        if found is not None:
            return found
        if len(releases) < per_page:
            break
    kind = "stable " if stable_only else ""
    raise CheckError(f"no published {kind}release found in {repo}")


def filter_client_crate_files(files: list[dict[str, object]]) -> list[str]:
    """Return sorted filenames touching any embedded `kiri-node-ctl` client crate.

    Checks both `filename` and `previous_filename` so renames out of an embedded
    client crate are never missed.
    """
    touched: list[str] = []
    for entry in files:
        if not isinstance(entry, dict):
            raise CheckError(f"malformed compare file entry: {entry!r}")
        name = entry.get("filename")
        if not isinstance(name, str) or not name:
            raise CheckError(f"compare file entry missing filename: {entry!r}")
        if name.startswith(CLIENT_CRATE_PREFIXES):
            touched.append(name)
        prev = entry.get("previous_filename")
        if isinstance(prev, str) and prev.startswith(CLIENT_CRATE_PREFIXES):
            touched.append(prev)
    return sorted(set(touched))


def evaluate_freshness(
    pin: dict[str, object],
    api_base: str,
    token: str | None = None,
    stable_only: bool = False,
    fetcher=github_get_json,
) -> dict[str, object]:
    """Compare pinned `kiri-node-ctl` rev against latest upstream release."""
    repo = str(pin["repo"])
    pinned_rev = str(pin["pinned_rev"])
    api = api_base.rstrip("/")

    latest = fetch_latest_release(api, repo, token, stable_only=stable_only, fetcher=fetcher)
    tag = str(latest["tag_name"])

    commit_obj = fetcher(f"{api}/repos/{repo}/commits/{urllib.parse.quote(tag, safe='')}", token)
    if not isinstance(commit_obj, dict) or not isinstance(commit_obj.get("sha"), str):
        raise CheckError(f"could not resolve commit SHA for {repo} tag {tag}")
    release_rev = commit_obj["sha"].lower()

    result: dict[str, object] = {
        **pin,
        "latest_tag": tag,
        "latest_prerelease": bool(latest.get("prerelease")),
        "latest_rev": release_rev,
        "up_to_date": True,
        "reason": "",
        "client_files_changed": [],
    }

    if pinned_rev == release_rev:
        result["reason"] = f"pinned rev matches latest release {tag} ({release_rev[:12]})"
        return result

    cmp_obj = fetcher(f"{api}/repos/{repo}/compare/{pinned_rev}...{release_rev}", token)
    if not isinstance(cmp_obj, dict):
        raise CheckError(f"unexpected compare payload for {pinned_rev}...{release_rev}")
    status = cmp_obj.get("status")
    if status not in ("identical", "behind", "ahead", "diverged"):
        raise CheckError(f"unexpected compare status {status!r} for {pinned_rev}...{release_rev}")

    if status in ("identical", "behind"):
        result["reason"] = (
            f"pinned rev ({pinned_rev[:12]}) is already at or ahead of latest release {tag} ({release_rev[:12]})"
        )
        return result

    files = cmp_obj.get("files")
    if not isinstance(files, list):
        raise CheckError(f"compare response for {pinned_rev}...{release_rev} missing valid `files` list")

    client_files = filter_client_crate_files(files)
    result["client_files_changed"] = client_files

    if client_files:
        result["up_to_date"] = False
        result["reason"] = (
            f"latest {repo} release {tag} ({release_rev[:12]}) changed {len(client_files)} "
            f"embedded client crate file(s) since pinned rev {pinned_rev[:12]}"
        )
        return result

    if len(files) >= COMPARE_FILES_LIMIT:
        result["up_to_date"] = False
        result["reason"] = (
            f"compare diff {pinned_rev[:12]}...{release_rev[:12]} hit the {COMPARE_FILES_LIMIT}-file API cap; "
            f"cannot verify embedded client crates are unchanged without bumping to {tag}"
        )
        return result

    result["reason"] = (
        f"latest {repo} release {tag} ({release_rev[:12]}) touched {len(files)} file(s), "
        f"none in embedded client crates"
    )
    return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Verify embedded kiri-node-ctl freshness.")
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path(__file__).resolve().parents[2],
        help="Path to the kiri repository root",
    )
    parser.add_argument(
        "--api-base",
        default=os.environ.get("GITHUB_API_URL", "https://api.github.com"),
        help="GitHub REST API base URL",
    )
    parser.add_argument(
        "--stable-only",
        action="store_true",
        help="Ignore GitHub pre-releases when selecting the latest kiri-linux release",
    )
    parser.add_argument(
        "--print-pin",
        action="store_true",
        help="Validate local Cargo.toml/Cargo.lock pin only without network calls",
    )
    parser.add_argument("--json", action="store_true", help="Emit JSON result")
    args = parser.parse_args(argv)

    try:
        pin = verify_local_pin(args.repo_root)
        if args.print_pin:
            if args.json:
                print(json.dumps(pin, indent=2, sort_keys=True))
            else:
                print(
                    f"kiri-node-ctl pin OK: {pin['repo']} @ {str(pin['pinned_rev'])[:12]} "
                    f"(v{pin['locked_version']}, crates: {', '.join(pin['locked_crates'])})"
                )
            return 0

        token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN") or None
        report = evaluate_freshness(
            pin,
            api_base=args.api_base,
            token=token,
            stable_only=args.stable_only,
        )
    except CheckError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    elif report["up_to_date"]:
        print(f"OK: {report['reason']}")
    else:
        print(f"STALE: {report['reason']}", file=sys.stderr)
        for path in report["client_files_changed"]:
            print(f"  - {path}", file=sys.stderr)
        print(
            "\nTo update:\n"
            f"  1. Set rev = \"{report['latest_rev']}\" for kiri-node-ctl in crates/kiri/Cargo.toml\n"
            "  2. Run `cargo update -p kiri-node-ctl`\n"
            f"  3. Update `cargoLock.outputHashes` in flake.nix (and NOTICE) for {report['latest_tag']} and run "
            "`cargo test -p kiri --test nix_flake --test hive_fleet_cli --locked`",
            file=sys.stderr,
        )
    return 0 if report["up_to_date"] else 1


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3
"""tests/regressions.tsv must name only checks that CI or the suites actually
execute. Each non-comment line has three tab-separated columns: check name,
issue or pull request (#N), and one line describing what broke.

Allowed check names:
  - NAME (no `/` or `::`): a named check in `tests/*.sh` (`t`, `code`, `check`,
    or `selected`).
  - `tests/ui/<file>.js`: a page test discovered and run by `scripts/ui-test.py`
    (not `fixture.js`, and calling `report(`).
  - `<crates|xtask>/.../<file>.rs::<test_fn>`: a Rust `#[test]` function in that
    file, not marked `#[ignore]`.
  - `guest/kernel/patches/<file>.patch`: a guest kernel patch checked by the
    kernel build.

Reads the repository files only (no engine, no network); prints any problem and
exits 1 if anything is wrong.

    python3 tests/lib/check-regressions.py
"""
import argparse
import os
import pathlib
import re
import sys

TESTS = pathlib.Path(__file__).resolve().parent.parent
REPO = TESTS.parent
TABLE = TESTS / "regressions.tsv"

IDENT = re.compile(r"[^\W\d]\w*")
RAW_STR = re.compile(r'(?:b|c)?r(#*)"')
NUMBER = re.compile(r"\d[\w]*(?:\.\d[\w]*)?")
SHELL_RUN = re.compile(r'(?:^|[\s;(&|])(?:t|code|check|selected)\s+"?([a-z0-9][a-z0-9_-]*)"?\s')
UI_PATH = re.compile(r"tests/ui/([A-Za-z0-9._-]+\.js)")
PATCH_PATH = re.compile(r"guest/kernel/patches/[A-Za-z0-9._-]+\.patch")
RUST_FN = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")


def defined_shell_checks(tests_dir):
    names = set()
    for p in sorted(tests_dir.glob("*.sh")):
        for line in p.read_text(encoding="utf-8").splitlines():
            if line.lstrip().startswith("#"):
                continue
            names.update(m.group(1) for m in SHELL_RUN.finditer(line + " "))
    return names


def discovered_ui_tests(repo):
    ui_dir = repo / "tests/ui"
    if not ui_dir.is_dir():
        return set()
    runner = repo / "scripts/ui-test.py"
    if not runner.is_file():
        return set()
    return {
        f"tests/ui/{entry.name}"
        for entry in sorted(ui_dir.iterdir())
        if entry.is_file() and entry.name.endswith(".js") and entry.name != "fixture.js"
    }


def tokenize_rust(src):
    toks = []
    i, n = 0, len(src)
    while i < n:
        c = src[i]
        if c.isspace():
            i += 1
        elif src.startswith("//", i):
            j = src.find("\n", i)
            i = n if j < 0 else j
        elif src.startswith("/*", i):
            depth, j = 0, i
            while j < n:
                if src.startswith("/*", j):
                    depth += 1
                    j += 2
                elif src.startswith("*/", j):
                    depth -= 1
                    j += 2
                    if depth == 0:
                        break
                else:
                    j += 1
            if depth != 0:
                raise ValueError("unclosed block comment")
            i = j
        elif (m := RAW_STR.match(src, i)) is not None:
            close = '"' + m.group(1)
            j = src.find(close, m.end())
            if j < 0:
                raise ValueError("unclosed raw string")
            toks.append(("str", src[i : j + len(close)]))
            i = j + len(close)
        elif c == '"' or (c in "bc" and src.startswith('"', i + 1)):
            j = i + (1 if c == '"' else 2)
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            if j >= n:
                raise ValueError("unclosed string")
            toks.append(("str", src[i : j + 1]))
            i = j + 1
        elif c == "'" or (c == "b" and src.startswith("'", i + 1)):
            q = i if c == "'" else i + 1
            if src.startswith("\\", q + 1):
                j = src.find("'", q + 3)
                if j < 0 or "\n" in src[q:j]:
                    raise ValueError("unclosed char literal")
                toks.append(("char", src[i : j + 1]))
                i = j + 1
            elif q + 2 < n and src[q + 2] == "'" and src[q + 1] != "\n":
                toks.append(("char", src[i : q + 3]))
                i = q + 3
            elif c == "'" and (m := IDENT.match(src, q + 1)) is not None:
                toks.append(("life", src[i : m.end()]))
                i = m.end()
            else:
                toks.append(("punct", c))
                i += 1
        elif c == "r" and src.startswith("#", i + 1) and (m := IDENT.match(src, i + 2)) is not None:
            toks.append(("ident", src[i + 2 : m.end()]))
            i = m.end()
        elif (m := IDENT.match(src, i)) is not None:
            toks.append(("ident", m.group()))
            i = m.end()
        elif c.isdigit():
            m = NUMBER.match(src, i)
            toks.append(("num", m.group()))
            i = m.end()
        else:
            toks.append(("punct", c))
            i += 1
    return toks


def match_brackets(toks):
    opens, closes = "([{", ")]}"
    pairs, stack = {}, []
    for idx, (kind, text) in enumerate(toks):
        if kind != "punct":
            continue
        if text in opens:
            stack.append(idx)
        elif text in closes:
            if not stack or opens.index(toks[stack[-1]][1]) != closes.index(text):
                raise ValueError(f"unbalanced {text!r}")
            o = stack.pop()
            pairs[o], pairs[idx] = idx, o
    if stack:
        raise ValueError(f"unclosed {toks[stack[-1]][1]!r}")
    return pairs


def _attr_is_test(tokens):
    names = [t for k, t in tokens if k == "ident"]
    if not names:
        return False
    if tokens[0] == ("ident", "test") and len(tokens) == 1:
        return True
    if tokens[-1] == ("ident", "test") and all(
        t in ((("punct", "::")),) or k == "ident" for k, t in tokens[:-1]
    ):
        return True
    if tokens[0] == ("ident", "cfg_attr") and ("ident", "test") in tokens[1:]:
        return True
    return False


def _attr_is_ignore(tokens):
    if not tokens:
        return False
    if tokens[0] == ("ident", "ignore"):
        return True
    if tokens[0] == ("ident", "cfg_attr") and ("ident", "ignore") in tokens[1:]:
        return True
    return False


def rust_tests_in_file(path):
    """Returns dict of fn_name -> is_ignored for every #[test] fn in `path`."""
    toks = tokenize_rust(path.read_text(encoding="utf-8"))
    pairs = match_brackets(toks)
    found = {}
    i, n = 0, len(toks)
    while i < n:
        attrs = []
        while (
            i + 1 < n
            and toks[i] == ("punct", "#")
            and toks[i + 1] == ("punct", "[")
            and (i + 1) in pairs
        ):
            close = pairs[i + 1]
            attrs.append(toks[i + 2 : close])
            i = close + 1
        if attrs and i < n:
            j = i
            if j < n and toks[j] == ("ident", "pub"):
                j += 1
                if j < n and toks[j] == ("punct", "(") and j in pairs:
                    j = pairs[j] + 1
            while j < n and toks[j][0] == "ident" and toks[j][1] in ("async", "unsafe", "const", "extern"):
                j += 1
                if j < n and toks[j][0] == "str":
                    j += 1
            if j + 1 < n and toks[j] == ("ident", "fn") and toks[j + 1][0] == "ident":
                fn_name = toks[j + 1][1]
                if any(_attr_is_test(a) for a in attrs):
                    ignored = any(_attr_is_ignore(a) for a in attrs)
                    found[fn_name] = found.get(fn_name, False) or ignored
                i = j + 2
                continue
        i += 1
    return found


def check_table(repo=REPO, table_path=None):
    repo = pathlib.Path(repo)
    table_path = pathlib.Path(table_path) if table_path is not None else repo / "tests/regressions.tsv"
    shell_checks = defined_shell_checks(repo / "tests")
    ui_tests = discovered_ui_tests(repo)
    rust_cache = {}
    errors = []
    seen = set()
    rows = 0
    rel_table = os.path.relpath(table_path, repo) if table_path.is_relative_to(repo) else str(table_path)

    for n, line in enumerate(table_path.read_text(encoding="utf-8").splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        rows += 1
        cols = line.split("\t")
        where = f"{rel_table}:{n}"
        if len(cols) != 3 or not re.fullmatch(r"#[0-9]+", cols[1]) or not cols[2].strip():
            errors.append(f"{where}: want NAME<tab>#N<tab>what broke, got {line!r}")
            continue
        name = cols[0]
        if name in seen:
            errors.append(f"{where}: {name} is listed twice")
        seen.add(name)

        if "::" in name:
            parts = name.split("::")
            if len(parts) != 2:
                errors.append(f"{where}: want <rust_file.rs>::<test_fn>, got {name!r}")
                continue
            rs_rel, fn_name = parts
            norm = pathlib.PurePosixPath(rs_rel)
            if (
                ".." in norm.parts
                or not rs_rel.endswith(".rs")
                or not rs_rel.startswith(("crates/", "xtask/"))
                or not RUST_FN.fullmatch(fn_name)
            ):
                errors.append(
                    f"{where}: Rust check must be <crates|xtask>/.../<file>.rs::<test_fn>, got {name!r}"
                )
                continue
            rs_path = repo / rs_rel
            if not rs_path.is_file():
                errors.append(f"{where}: no Rust file {rs_rel}")
                continue
            if rs_rel not in rust_cache:
                try:
                    rust_cache[rs_rel] = rust_tests_in_file(rs_path)
                except ValueError as exc:
                    errors.append(f"{where}: cannot scan {rs_rel}: {exc}")
                    rust_cache[rs_rel] = None
                    continue
            tests = rust_cache[rs_rel]
            if tests is None:
                continue
            if fn_name not in tests:
                errors.append(f"{where}: no #[test] fn {fn_name} in {rs_rel}")
            elif tests[fn_name]:
                errors.append(f"{where}: #[test] fn {fn_name} in {rs_rel} is marked #[ignore]")
        elif "/" in name:
            if UI_PATH.fullmatch(name):
                ui_file = repo / name
                if not ui_file.is_file():
                    errors.append(f"{where}: no UI test file {name}")
                elif name not in ui_tests:
                    errors.append(f"{where}: {name} is not discovered by scripts/ui-test.py")
                elif "report(" not in ui_file.read_text(encoding="utf-8"):
                    errors.append(f"{where}: UI test {name} never calls report()")
            elif PATCH_PATH.fullmatch(name):
                if not (repo / name).is_file():
                    errors.append(f"{where}: no kernel patch {name}")
            elif name.endswith(".rs"):
                errors.append(
                    f"{where}: bare Rust file {name} is not allowed; name a concrete #[test] as {name}::<test_fn>"
                )
            else:
                errors.append(
                    f"{where}: {name} is not an executed CI check (use a tests/*.sh check name, "
                    "tests/ui/<file>.js, <rust_file.rs>::<test_fn>, or guest/kernel/patches/<file>.patch)"
                )
        else:
            if name not in shell_checks:
                errors.append(f"{where}: no check named {name} in tests/*.sh")

    return rows, errors


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=pathlib.Path, default=REPO)
    args = parser.parse_args(argv)
    rows, errors = check_table(args.repo)
    for err in errors:
        print(err)
    print(f"{rows} regression checks listed, {len(errors)} problem(s)")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Collects the licences a program has to bring along: of what others made and what is in it. `licenses.toml` in the
repository's root says which programs there are, what each is built of and where its texts go; the script itself knows no
repository. It needs Python 3.11, and cargo with the toolchain of the repository where a program has Rust in it.

    python3 scripts/licenses.py                    # writes all files
    python3 scripts/licenses.py server tui         # these alone
    python3 scripts/licenses.py --check [NAME…]    # compares instead: fails if a file is not current (CI)
    python3 scripts/licenses.py --config FILE      # another licenses.toml; its folder is the repository's root

What is in a program:

- **Crates**, as cargo builds it with these features for these systems (`cargo tree`): without what only builds or tests it.
  Of a procedural macro its own text, for what it writes into the program, not those of what it is made of. In a crate's folder
  may lie texts of others whose code it has in it: they are taken, too. And Rust's standard library, whose list the toolchain
  has.
- **Packages of npm**, as the built bundle has them: those its source maps name, not those of a lock file. A script in the
  bundle without a source map is an error, unless `without-map` names it.
- **Other works**, which `licenses.toml` names with their text: fonts, icons, code taken over. A program names those in it
  (`works`); what lies in a crate of the repository's own comes along with it (`in`, with the feature that brings it).

The repository's own crates and packages are left out: their licence is the program's. Where a work may be taken under one of
several licences, the text of one is enough. A crate or package that brings no text needs one taken from its repository, named
in `licenses/texts.toml` beside this script or in `[texts]` of `licenses.toml`: without it the script fails. Where a licence asks for the source (MPL, GPL and their kin), the name says
where it is.

A file is made as Flutter reads licences, which is as good to read elsewhere: the names, one a line, an empty line, the text;
between two texts a line of 80 hyphens. Each text is there once, for all it belongs to.
"""

import argparse
import fnmatch
import functools
import html
import json
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path

SEPARATOR = "\n" + "-" * 80 + "\n"
TEXT = re.compile(r"(un)?licen[cs]e|copying|notice|copyright|acknowledg|third.?party", re.I)
# A folder of texts, each named after its licence (LICENSES/MIT.txt): those of the folder it is in.
FOLDER = re.compile(r"licen[cs]es?", re.I)
CODE = {".rs", ".go", ".pl", ".py", ".c", ".h", ".js", ".ts", ".json", ".toml", ".html"}
# Folders of a crate or package that are not in the program.
APART = {"tests", "test", "benches", "examples", "fuzz", "node_modules"}
# Licences that ask for the source.
SOURCE = re.compile(r"GPL|MPL|EPL|CDDL|EUPL")


def fail(message):
    sys.exit(f"licenses: {message}")


def read(path):
    try:
        return path.read_text(encoding="utf-8", errors="replace")
    except FileNotFoundError:
        fail(f"{path} is not there")


def run(*command, cwd):
    done = subprocess.run(command, cwd=cwd, stdout=subprocess.PIPE, text=True)
    if done.returncode:
        fail(f"{' '.join(map(str, command[:2]))} failed in {cwd}")
    return done.stdout


def chosen(files, licence):
    """Of the texts in one folder those that are needed: all, or one of those to choose from and the notices."""
    if len(files) < 2 or not re.search(r"\bOR\b|/", licence) or re.search(r"\bAND\b", licence):
        return files
    notices = [f for f in files if re.match(r"notice|copyright|acknowledg|third", f.name, re.I)]
    others = [f for f in files if f not in notices]
    for wanted in ("MIT", "BSD", "ISC", "ZLIB"):
        if one := [f for f in others if wanted in f.name.upper()]:
            return one + notices
    return [f for f in others if "APACHE" not in f.name.upper()] + notices or files


def texts_in(folder, licence):
    """The texts in a crate's or package's folder: its own, and those of others whose code is in it."""
    folders = {}
    for path in sorted(folder.rglob("*")):
        inside = path.relative_to(folder)
        if not path.is_file() or path.suffix in CODE or APART & set(inside.parts[:-1]):
            continue
        if FOLDER.fullmatch(inside.parent.name):
            folders.setdefault(inside.parent.parent, []).append(path)
        elif TEXT.search(path.name):
            folders.setdefault(inside.parent, []).append(path)
    own = [read(f) for f in chosen(folders.pop(Path("."), []), licence)]
    nested = []
    for files in folders.values():
        # What lies in a crate is under its own licence: a choice only where the names offer one.
        names = " ".join(f.name.upper() for f in files)
        nested += [read(f) for f in chosen(files, "MIT OR Apache-2.0" if "MIT" in names and "APACHE" in names else "")]
    return own, nested


@functools.cache
def packages_of(manifest, targets):
    """All packages cargo knows for the manifest on these systems, by name and version."""
    command = ["cargo", "metadata", "--format-version=1", "--locked", "--all-features", "--manifest-path", manifest]
    known = {}
    for target in targets:
        listed = json.loads(run(*command, "--filter-platform", target, cwd=manifest.parent))["packages"]
        known.update({(p["name"], p["version"]): p for p in listed})
    return known


def crates(manifest, targets, package=None, features=(), default_features=True):
    """What cargo builds the program of on any of the systems, with these features: each package and what is on in it."""
    command = ["cargo", "tree", "--locked", "--manifest-path", manifest, "--prefix=none", "--format={p}\t{f}"]
    command += ["--package", package] if package else []
    command += ["--features", ",".join(features)] if features else []
    command += [] if default_features else ["--no-default-features"]
    command += [word for target in targets for word in ("--target", target)]
    # What is in the program; and the macros, whose own crates are asked for apart: they only run in the compiler.
    lines = run(*command, "--edges=normal,no-proc-macro", cwd=manifest.parent).splitlines()
    lines += [line for line in run(*command, "--edges=normal", cwd=manifest.parent).splitlines() if "(proc-macro)" in line]
    known = packages_of(manifest, tuple(targets))
    found = {}
    for line in filter(None, lines):
        package, _, on = line.partition("\t")
        # A star after it says that the tree has shown it before.
        found.setdefault(tuple(package.split()[:2]), set()).update(on.removesuffix(" (*)").strip().split(","))
    return [(known[name, version.removeprefix("v")], on) for (name, version), on in sorted(found.items())]


def of_the_standard_library(folder):
    """What Rust says about its standard library, in the toolchain: its own licence and those of the crates in it."""
    pinned = next((f for f in (up / "rust-toolchain.toml" for up in (folder, *folder.parents)) if f.exists()), None)
    version = run("rustc", "--version", cwd=folder).split()[1]
    if pinned and (wanted := tomllib.loads(read(pinned))["toolchain"]["channel"]) != version:
        fail(f"Rust {wanted} is needed, not {version}")
    docs = Path(run("rustc", "--print", "sysroot", cwd=folder).strip()) / "share/doc/rust"
    page = read(docs / "COPYRIGHT-library.html")
    mit = read(docs / "licenses/MIT.txt")
    own = "Copyright (c) The Rust Project Developers (see https://thanks.rust-lang.org)\n"
    own += "Copyright (c) 2014 Alex Crichton\nCopyright (c) 2019 The Crossbeam Project Developers\n\n"
    entries = [
        ("Rust's standard library", own + mit[mit.index("Permission is hereby") :]),
        ("Unicode's data (in Rust's standard library)", read(docs / "licenses/Unicode-3.0.txt")),
    ]
    for part in page.split("<h3>📦 ")[1:]:
        name = html.unescape(part[: part.index("</h3>")])
        licence = html.unescape(re.sub(r"<[^>]*>", "", re.search(r"<b>License:</b>(.*?)</p>", part, re.S)[1]))
        files = re.findall(r"<summary><code>(.*?)</code></summary>\s*<pre>\n?(.*?)</pre>", part, re.S)
        paths = {Path(html.unescape(file)): html.unescape(text) for file, text in files}
        entries += [(f"{name} (in Rust's standard library)", paths[f]) for f in chosen(list(paths), licence)]
    return entries


def bundled(folder, without_map):
    """The folders of the npm packages in a built bundle, by its source maps."""
    scripts = [f for f in sorted(folder.rglob("*")) if f.suffix in {".js", ".mjs"}]
    if not scripts:
        fail(f"no build in {folder}")
    found = set()
    for script in scripts:
        source_map = script.with_name(script.name + ".map")
        if not source_map.exists():
            if script.name in without_map:
                continue
            fail(f"{script} has no source map: what is in it?")
        for source in json.loads(read(source_map))["sources"]:
            if source and (inside := re.match(r".*/node_modules/(@[^/]+/)?[^/]+", os.path.normpath(script.parent / source))):
                found.add(Path(inside[0]))
    return sorted(found)


class Repository:
    def __init__(self, config):
        self.root = config.parent
        self.config = tomllib.loads(read(config))
        # What comes with the script, and over it the repository's own.
        beside = Path(__file__).resolve().parent / "licenses"
        common = tomllib.loads(read(beside / "texts.toml")).items()
        self.by_hand = {name: beside / file for name, file in common}
        self.by_hand.update({name: self.root / file for name, file in self.config.get("texts", {}).items()})
        self.idle = set()
        self.without = set()

    def of_a_work(self, name, version, licence, folder, where):
        """The texts of a crate or package, each with its name."""
        own, nested = texts_in(folder, licence)
        by_hand = self.by_hand.get(name) or next((f for n, f in self.by_hand.items() if fnmatch.fnmatchcase(name, n)), None)
        if own and name in self.by_hand:
            self.idle.add(name)
        if not own:
            if not by_hand:
                self.without.add(f"{name} {version} ({licence or 'no licence named'})")
                return []
            own = [read(by_hand)]
        if SOURCE.search(licence) and not re.search(r"\bOR\b|/", licence):
            name = f"{name} (source: {where})"
        return [(name, text) for text in own + nested]

    def of_another(self, work):
        return work["name"], work.get("before", "") + read(self.root / work["file"])

    def of_crates(self, about):
        manifest = self.root / about["manifest"]
        targets = about.get("targets") or self.config["targets"]
        ours = about.get("ours") or self.config["ours"]
        apart = [self.root / folder for folder in self.config.get("vendored", [])]
        entries = []
        asked = (about.get("package"), about.get("features", ()), about.get("default-features", True))
        for package, on in crates(manifest, targets, *asked):
            name, version, licence = package["name"], package["version"], package["license"] or ""
            folder = Path(package["manifest_path"]).parent
            if package["source"] is None:
                if licence not in ours and not any(folder.is_relative_to(other) for other in apart):
                    fail(f"{name} is ours and {licence or 'without a licence'}, not {' or '.join(ours)}")
                inside = {name, *(f"{name}/{feature}" for feature in on)}
                entries += [self.of_another(work) for work in self.config["works"].values() if inside & set(work.get("in", []))]
                continue
            where = package["source"].removeprefix("git+")
            if where.startswith("registry+"):
                where = f"https://crates.io/crates/{name}/{version}"
            entries += self.of_a_work(name, version, licence, folder, where)
        return entries + of_the_standard_library(manifest.parent)

    def of_a_bundle(self, about):
        entries = []
        for folder in bundled(self.root / about["bundle"], about.get("without-map", [])):
            package = json.loads(read(folder / "package.json"))
            name, version, licence = package["name"], package["version"], package.get("license", "")
            licence = licence if isinstance(licence, str) else licence.get("type", "")
            where = f"https://www.npmjs.com/package/{name}/v/{version}"
            entries += self.of_a_work(name, version, licence, folder, where)
        return entries

    def of_program(self, about):
        entries = []
        for crate in about.get("crates", []):
            entries += self.of_crates(crate)
        for package in about.get("npm", []):
            entries += self.of_a_bundle(package)
        entries += [self.of_another(self.config["works"][name]) for name in about.get("works", [])]
        for file in about.get("with", []):
            for part in read(self.root / file).split(SEPARATOR):
                names, text = part.split("\n\n", 1)
                entries += [(name, text) for name in names.split("\n")]
        if self.without:
            fail(f"these bring no text and need one, see `texts`: {', '.join(sorted(self.without))}")
        return joined(entries, about.get("head"))


def tidy(text):
    """The text with the line ends and the quiet of a plain file; the line that parts licences may not be in it."""
    lines = [line.rstrip() for line in text.replace("\r\n", "\n").replace("\ufeff", "").split("\n")]
    lines = ["-" * 79 if re.fullmatch(r"-{80}", line) else line for line in lines]
    return "\n".join(lines).strip("\n")


def joined(entries, head):
    names = {}
    for name, text in entries:
        names.setdefault(tidy(text), set()).add(name)
    parts = sorted("\n".join(sorted(who)) + "\n\n" + text for text, who in names.items())
    return SEPARATOR.join(([tidy(head)] if head else []) + parts) + "\n"


def main():
    parser = argparse.ArgumentParser(description="Collects the licences a program has to bring along.")
    parser.add_argument("--check", action="store_true", help="compare instead of writing")
    parser.add_argument("--config", type=Path, default=Path(__file__).resolve().parent.parent / "licenses.toml")
    parser.add_argument("names", nargs="*", metavar="NAME", help="the programs of licenses.toml; all without one")
    arguments = parser.parse_args()
    repository = Repository(arguments.config.resolve())
    programs = repository.config["programs"]
    if unknown := set(arguments.names) - set(programs):
        fail(f"licenses.toml has no {', '.join(sorted(unknown))}")
    stale = []
    for name, about in programs.items():
        if arguments.names and name not in arguments.names:
            continue
        content = repository.of_program(about)
        path = repository.root / about["file"]
        if arguments.check:
            if not path.exists() or read(path) != content:
                stale.append(name)
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8", newline="\n")
        print(f"{name}: {about['file']}, {content.count(SEPARATOR) + 1} texts, {len(content.encode()) // 1024} KB")
    if stale:
        fail(f"not current: run python3 scripts/licenses.py {' '.join(stale)}")
    if repository.idle:
        fail(f"brings a text by now: {', '.join(sorted(repository.idle))} – remove it from `texts`")


if __name__ == "__main__":
    main()

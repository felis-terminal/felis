#!/usr/bin/env python3
from __future__ import annotations

import datetime
import re
import sys
import tomllib
from pathlib import Path

USAGE = """usage: tools/release/changelog.py preview
       tools/release/changelog.py release [--rc | <yyyy-mm-dd>]

An unreleased CHANGELOG entry is a file changelog.d/<section>/<slug>.md that
holds one or more Markdown list items; <section> is added, changed,
deprecated, removed, fixed or security.

preview: prints the entries as the next version's section will read, and
refuses a misplaced or malformed one.

release: moves the entries into CHANGELOG.md under a section for the root
Cargo.toml's `[workspace.package] version`, dated <yyyy-mm-dd> (default
today), adds the version's compare link, and deletes the files. With none left
and the section written, it does nothing, so it can be rerun. --rc makes the
same checks and leaves the entries for the final release.
"""
FRAGMENTS = Path("changelog.d")
CHANGELOG = Path("CHANGELOG.md")
SECTIONS = ("added", "changed", "deprecated", "removed", "fixed", "security")
HEADING_RE = re.compile(r"^## \[([^]]+)\]", re.M)
LINK_RE = re.compile(r"^\[[^]]+\]: (\S+)/(?:compare|releases/tag)/\S+$", re.M)


class ChangelogError(Exception):
    pass


def fragment_paths() -> list[Path]:
    return sorted(path for path in FRAGMENTS.rglob("*") if not path.is_dir())


def read_entry(path: Path) -> str:
    text = path.read_text(encoding="utf-8").strip()
    if not text.startswith("- "):
        raise ChangelogError(f"{path} does not start with a `- ` list item")
    for line in text.splitlines():
        if line and not line.startswith(("- ", "  ")):
            raise ChangelogError(f"{path} holds more than list items: {line!r}")
    return text


def render() -> str:
    entries: dict[str, list[str]] = {section: [] for section in SECTIONS}
    for path in fragment_paths():
        parts = path.relative_to(FRAGMENTS).parts
        if len(parts) != 2 or parts[0] not in entries or path.suffix != ".md":
            raise ChangelogError(
                f"{path} is not {FRAGMENTS}/<section>/<slug>.md with a section of "
                f"{', '.join(SECTIONS)}"
            )
        entries[parts[0]].append(read_entry(path))
    return "\n\n".join(
        f"### {section.capitalize()}\n\n" + "\n".join(items)
        for section, items in entries.items()
        if items
    )


def app_version() -> str:
    try:
        manifest = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))
        return manifest["workspace"]["package"]["version"]
    except (tomllib.TOMLDecodeError, KeyError) as error:
        raise ChangelogError(
            "Cargo.toml declares no [workspace.package] version"
        ) from error


def release(date: str, *, candidate: bool = False) -> None:
    version = app_version()
    paths = fragment_paths()
    body = render()
    changelog = CHANGELOG.read_text(encoding="utf-8")
    has_section = f"## [{version}]" in changelog
    if not body:
        if has_section or candidate:
            print(f"changelog: no entries to move for {version}")
            return
        raise ChangelogError(f"{FRAGMENTS} holds no entries for {version}")
    if has_section:
        raise ChangelogError(
            f"{CHANGELOG} already has a {version} section, but {FRAGMENTS} holds "
            "entries; bump [workspace.package] version in Cargo.toml, or, if this "
            f"release already moved its entries, restore {CHANGELOG} and {FRAGMENTS} "
            "from main and run this again"
        )
    if candidate:
        print(f"changelog: a {version} candidate leaves {len(paths)} entries in place")
        return

    try:
        datetime.date.fromisoformat(date)
    except ValueError as error:
        raise ChangelogError(f"{date} is not a yyyy-mm-dd date") from error
    newest = HEADING_RE.search(changelog)
    link = LINK_RE.search(changelog)
    if newest is None or link is None:
        raise ChangelogError(f"{CHANGELOG} has no version section or no version link")
    CHANGELOG.write_text(
        changelog[: newest.start()]
        + f"## [{version}] - {date}\n\n{body}\n\n"
        + changelog[newest.start() : link.start()]
        + f"[{version}]: {link[1]}/compare/v{newest[1]}...v{version}\n"
        + changelog[link.start() :],
        encoding="utf-8",
    )
    for path in paths:
        path.unlink()
    print(f"changelog: moved {len(paths)} entries into the {version} section")


def main(argv: list[str]) -> int:
    try:
        match argv:
            case ["preview"]:
                print(render())
            case ["release"]:
                release(datetime.date.today().isoformat())
            case ["release", "--rc"]:
                release("", candidate=True)
            case ["release", date]:
                release(date)
            case _:
                print(USAGE, file=sys.stderr, end="")
                return 64
    except (ChangelogError, OSError, UnicodeError) as error:
        print(f"changelog: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))

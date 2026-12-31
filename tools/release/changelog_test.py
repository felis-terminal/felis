"""Tests for tools/release/changelog.py on a throwaway changelog."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

import pytest

TOOL = Path(__file__).with_name("changelog.py")
CHANGELOG = """# Changelog

Preamble.

## [0.2.0] - 2026-10-14

### Added

- Something old.

[0.2.0]: https://example.invalid/felis/compare/v0.1.0...v0.2.0
[0.1.0]: https://example.invalid/felis/releases/tag/v0.1.0
"""


def run(repo: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(TOOL), *args],
        cwd=repo,
        check=False,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )


def add(repo: Path, name: str, text: str) -> Path:
    path = repo / "changelog.d" / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


def set_version(repo: Path, version: str) -> None:
    repo.joinpath("Cargo.toml").write_text(
        f'[workspace.package]\nversion = "{version}"\n', encoding="utf-8"
    )


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    set_version(tmp_path, "0.3.0")
    tmp_path.joinpath("CHANGELOG.md").write_text(CHANGELOG, encoding="utf-8")
    return tmp_path


def test_preview_orders_sections_and_keeps_wrapped_items_whole(repo: Path) -> None:
    add(repo, "fixed/b.md", "- Fix b,\n  wrapped.\n")
    add(repo, "fixed/a.md", "- Fix a,\n  wrapped.\n")
    add(repo, "added/c.md", "- Add c.\n")
    result = run(repo, "preview")
    assert result.returncode == 0, result.stderr
    assert result.stdout == (
        "### Added\n\n- Add c.\n\n"
        "### Fixed\n\n- Fix a,\n  wrapped.\n- Fix b,\n  wrapped.\n"
    )


def test_preview_without_entries_prints_nothing(repo: Path) -> None:
    result = run(repo, "preview")
    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == ""


def test_release_moves_the_entries_into_a_section_for_the_workspace_version(
    repo: Path,
) -> None:
    entry = add(repo, "fixed/a.md", "- Fix a.\n")
    result = run(repo, "release", "2026-10-20")
    assert result.returncode == 0, result.stderr
    assert repo.joinpath("CHANGELOG.md").read_text(encoding="utf-8") == (
        CHANGELOG.replace(
            "## [0.2.0]",
            "## [0.3.0] - 2026-10-20\n\n### Fixed\n\n- Fix a.\n\n## [0.2.0]",
        ).replace(
            "[0.2.0]: ",
            "[0.3.0]: https://example.invalid/felis/compare/v0.2.0...v0.3.0\n[0.2.0]: ",
        )
    )
    assert not entry.exists()


@pytest.mark.parametrize(
    ("name", "text"),
    [
        pytest.param("fixes/a.md", "- Fix a.\n", id="an unknown section"),
        pytest.param("a.md", "- Fix a.\n", id="an entry outside any section"),
        pytest.param("fixed/a.txt", "- Fix a.\n", id="a file that is not Markdown"),
        pytest.param("fixed/a.md", "Fix a.\n", id="an entry that is not a list item"),
        pytest.param("fixed/a.md", "- Fix a.\n\n## b\n", id="a heading in an entry"),
        pytest.param("fixed/a.md", "", id="an empty entry"),
    ],
)
def test_a_malformed_entry_is_refused_and_nothing_is_written(
    repo: Path, name: str, text: str
) -> None:
    entry = add(repo, name, text)
    assert run(repo, "preview").returncode == 1
    assert run(repo, "release").returncode == 1
    assert entry.exists()
    assert repo.joinpath("CHANGELOG.md").read_text(encoding="utf-8") == CHANGELOG


def test_a_rerun_after_the_entries_moved_changes_nothing(repo: Path) -> None:
    add(repo, "fixed/a.md", "- Fix a.\n")
    assert run(repo, "release", "2026-10-20").returncode == 0
    moved = repo.joinpath("CHANGELOG.md").read_text(encoding="utf-8")
    assert run(repo, "release").returncode == 0
    assert repo.joinpath("CHANGELOG.md").read_text(encoding="utf-8") == moved


def test_a_candidate_leaves_the_entries_in_place(repo: Path) -> None:
    entry = add(repo, "fixed/a.md", "- Fix a.\n")
    result = run(repo, "release", "--rc")
    assert result.returncode == 0, result.stderr
    assert entry.exists()
    assert repo.joinpath("CHANGELOG.md").read_text(encoding="utf-8") == CHANGELOG


@pytest.mark.parametrize("args", [(), ("--rc",)], ids=["final", "candidate"])
def test_release_before_the_version_bump_is_refused(
    repo: Path, args: tuple[str, ...]
) -> None:
    set_version(repo, "0.2.0")
    entry = add(repo, "fixed/a.md", "- Fix a.\n")
    result = run(repo, "release", *args)
    assert result.returncode == 1
    assert "already has a 0.2.0 section" in result.stderr
    assert entry.exists()


def test_release_refuses_a_malformed_date(repo: Path) -> None:
    entry = add(repo, "fixed/a.md", "- Fix a.\n")
    assert run(repo, "release", "yesterday").returncode == 1
    assert entry.exists()


def test_release_without_entries_is_refused(repo: Path) -> None:
    assert run(repo, "release").returncode == 1

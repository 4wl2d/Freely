"""Catch stale relative links after source and documentation moves, without network access."""
import re
import unittest
from pathlib import Path
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]
# Project guides use inline Markdown links or an HTML img with a quoted source.
LINK = re.compile(r'(?:\]\(|<img\b[^>]*?\bsrc=")([^\s")]+)[")]')


def local_links(document):
    fence = None
    for number, line in enumerate(document.read_text(encoding="utf-8").splitlines(), 1):
        marker = line.lstrip()[:3]
        if marker in {"```", "~~~"}:
            if not fence:
                fence = marker
            elif fence == marker:
                fence = None
            continue
        if fence:
            continue
        for address in LINK.findall(line):
            url = urlsplit(address)
            if not url.scheme and not url.netloc:
                yield number, unquote(url.path), unquote(url.fragment)


def headings(document):
    for line in document.read_text(encoding="utf-8").splitlines():
        if match := re.match(r"^#{1,6}\s+(.+)", line):
            yield re.sub(r"[^\w\- ]", "", match[1].strip().lower()).replace(" ", "-")


class DocumentationLinks(unittest.TestCase):
    def test_guides_link_to_existing_files_and_sections(self):
        documents = [
            ROOT / "README.md", ROOT / "CONTRIBUTING.md", ROOT / "THIRD_PARTY_NOTICES.md",
            ROOT / "script/windows/README.md", *(ROOT / "Benchmarks/STT").glob("*.md"),
            *(ROOT / "docs").rglob("*.md"),
        ]
        for document in documents:
            for line, path, section in local_links(document):
                with self.subTest(source=f"{document.relative_to(ROOT)}:{line}", path=path, section=section):
                    target = (document.parent / path).resolve() if path else document
                    self.assertTrue(target.is_relative_to(ROOT), "link leaves the repository")
                    self.assertTrue(target.exists(), "missing file or directory")
                    if section and target.suffix == ".md":
                        self.assertIn(section, set(headings(target)), "missing section")


if __name__ == "__main__":
    unittest.main()

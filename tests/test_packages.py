"""What the release workflow accepts and what the packages contain."""

import os
import re
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
VERSION_CHECK = re.compile(r"- name: Check that the tag.*\n +run: \|\n((?: {10}.*\n)+)")
SHIPPED = re.compile(r"^cp --parents ([^$]+) \"\$out\"$", re.MULTILINE)
LINK = re.compile(r"\]\(([^)#\s]+)")
# A file named in backquotes, such as `src/platform.rs` or `CMakeLists.txt`.
FILE = re.compile(r"`([\w./-]+\.(?:c|h|hlsl|rs|sh|svg|toml|txt|wgsl|xml))`")


class Release(unittest.TestCase):
    @unittest.skipIf(os.name == "nt", "a bare bash can be the one from WSL")
    def test_a_tag_needs_its_version_in_all_three_files(self):
        """The builds pass --locked, so an old version in Cargo.lock stops them later."""
        workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        script = textwrap.dedent(VERSION_CHECK.search(workflow)[1])
        files = {
            "Cargo.toml": '[package]\nname = "marslight"\nversion = "{}"\n',
            "Cargo.lock": '[[package]]\nname = "marslight"\nversion = "{}"\n\n'
            '[[package]]\nname = "other"\nversion = "0.2.0"\n',
            "CHANGELOG.md": "# Changelog\n\n## [{}] - 2027-01-01\n",
        }
        for stale in (None, *files):
            with self.subTest(stale=stale), tempfile.TemporaryDirectory() as folder:
                for name, text in files.items():
                    version = "0.1.0" if name == stale else "0.2.0"
                    (Path(folder) / name).write_text(text.format(version), encoding="utf-8")
                result = subprocess.run(
                    ["bash", "-e", "-c", script],
                    cwd=folder,
                    env={**os.environ, "GITHUB_REF_NAME": "v0.2.0"},
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(result.returncode, 0 if stale is None else 1)
                self.assertIn(stale or "", result.stdout)


class Notices(unittest.TestCase):
    def test_links_in_shipped_documents_lead_to_shipped_files(self):
        """notices.sh keeps the paths, but a package has only a few of the files."""
        script = (ROOT / "packaging/notices.sh").read_text(encoding="utf-8")
        shipped = {ROOT / name for name in SHIPPED.search(script)[1].replace("\\\n", " ").split()}
        for folder in ("vendor", "assets/icons"):
            shipped.update((ROOT / folder).rglob("LICENSE*"))
        checked = 0
        for document in sorted(shipped):
            self.assertTrue(document.is_file(), document)
            if document.suffix != ".md":
                continue
            for link in LINK.findall(document.read_text(encoding="utf-8")):
                if not re.match(r"[a-z]+:", link):
                    checked += 1
                    with self.subTest(document=document.name, link=link):
                        self.assertTrue((document.parent / link).resolve() in shipped)
        self.assertGreater(checked, 5)

    def test_files_named_in_the_notices_exist(self):
        """They are plain names, because packages do not have these files."""
        notices = (ROOT / "VENDOR_NOTICES.md").read_text(encoding="utf-8")
        files = []
        for folder, folders, contents in os.walk(ROOT):
            # Cargo adds and removes files in target while this runs.
            folders[:] = [name for name in folders if name not in (".git", "target")]
            place = Path(folder).relative_to(ROOT)
            files += [f"/{(place / name).as_posix()}" for name in contents]
        names = set(FILE.findall(notices))
        self.assertGreater(len(names), 10)
        for name in sorted(names):
            with self.subTest(name=name):
                self.assertTrue(any(file.endswith(f"/{name}") for file in files))

    def test_the_origin_of_every_icon_is_stated(self):
        notices = (ROOT / "VENDOR_NOTICES.md").read_text(encoding="utf-8")
        own = {name for name in FILE.findall(notices) if name.endswith(".svg")}
        icons = list(ROOT.glob("assets/icons/*.svg"))
        self.assertGreater(len(icons), 20)
        for icon in icons:
            with self.subTest(icon=icon.name):
                lucide = 'class="lucide ' in icon.read_text(encoding="utf-8")
                self.assertNotEqual(lucide, icon.name in own)


if __name__ == "__main__":
    unittest.main()

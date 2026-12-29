"""Links, tests and commands named in documents and workflows exist, scripts can
be run, and the interface uses one word for one thing."""

import re
import shlex
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FENCE = re.compile(r"^( *)```.*?^\1```", re.MULTILINE | re.DOTALL)
LINK = re.compile(r"\]\(([^)\s]+)\)")
IMAGE = re.compile(r'<img\b[^>]*\bsrc="([^"]+)"')
HEADING = re.compile(r"^#+ +(.+)$", re.MULTILINE)
SOURCE = re.compile(r"`(src/[\w/]+\.\w+)`")
# The first cell of a table row that starts with a file or a folder.
MODULE_ROW = re.compile(r"^\| (`[\w/]+(?:\.rs|/)`[^|]*) \|", re.MULTILINE)
MODULE = re.compile(r"^(?:pub )?mod (\w+);", re.MULTILINE)
# A backquoted name of at least four words, such as `a_full_queue_drops_frames`.
SENTENCE = re.compile(r"`([a-z0-9]+(?:_[a-z0-9]+){3,})`")
CARGO_TEST = re.compile(r"\bcargo test\b((?:[^\n|`;&\\]|\\\n)*)")
# A string of several words or with a capital is a text. The others are names.
TEXT = re.compile(r'''(?<!expect\()"((?=[^"\\]*[ A-Z])(?:[^"\\]|\\.)*)"''')
# The way to a preference, such as **Preferences → Session**.
PREFERENCE = re.compile(r"\*\*Preferences\s→\s([^*]+)\*\*")
WITH_VALUE = {"--features", "--manifest-path", "--test", "-p", "--target-dir"}


def documents():
    for pattern in ("*.md", "docs/**/*.md", "packaging/**/*.md"):
        yield from ROOT.glob(pattern)


def text(path):
    return FENCE.sub("", path.read_text(encoding="utf-8"))


def anchors(path):
    """The names that GitHub gives to headings."""
    return {
        re.sub(r"[^\w\- ]", "", heading.strip().lower()).replace(" ", "-")
        for heading in HEADING.findall(text(path))
    }


class Links(unittest.TestCase):
    def test_relative_links_lead_to_files_and_headings(self):
        checked = 0
        for document in documents():
            content = text(document)
            for link in LINK.findall(content) + IMAGE.findall(content):
                if re.match(r"[a-z]+:", link):
                    continue
                checked += 1
                with self.subTest(document=str(document.relative_to(ROOT)), link=link):
                    name, _, anchor = link.partition("#")
                    target = document.parent / name if name else document
                    self.assertTrue(target.exists())
                    if anchor:
                        self.assertIn(anchor, anchors(target))
        self.assertGreater(checked, 50)


class Sources(unittest.TestCase):
    def test_sources_named_in_documents_exist(self):
        checked = 0
        for document in documents():
            if document.name == "VENDOR_NOTICES.md":  # Names files of other projects.
                continue
            for name in SOURCE.findall(text(document)):
                checked += 1
                with self.subTest(document=str(document.relative_to(ROOT)), name=name):
                    self.assertTrue((ROOT / name).exists())
        self.assertGreater(checked, 10)

    def test_the_module_tables_name_every_source_once(self):
        """A row for a whole folder covers the files in it."""
        listed = [name for table in self.module_tables() for name in table]
        for name in listed:
            with self.subTest(name=name):
                self.assertTrue((ROOT / "src" / name).exists())
        self.assertEqual(len(listed), len(set(listed)))
        folders = tuple(name.rstrip("/") + "/" for name in listed if "." not in name)
        for path in (ROOT / "src").glob("**/*.rs"):
            name = path.relative_to(ROOT / "src").as_posix()
            if name == "lib.rs" or name.startswith(folders) or name.endswith("tests.rs"):
                continue
            with self.subTest(source=name):
                self.assertTrue(name in listed, "not in the table")

    def test_each_module_table_describes_its_own_crate(self):
        tables = self.module_tables()
        self.assertEqual(len(tables), 2)
        for root, table in zip(("main.rs", "lib.rs"), tables):
            modules = set(MODULE.findall((ROOT / "src" / root).read_text(encoding="utf-8")))
            self.assertGreater(len(modules), 10)
            for name in table:
                module = name.split("/")[0].removesuffix(".rs")
                with self.subTest(crate=root, name=name):
                    self.assertTrue(name == root or module in modules, "in the other crate")

    def module_tables(self):
        """The paths below src/ that each table of modules names."""
        section = text(ROOT / "ARCHITECTURE.md").partition("\n## Modules\n")[2]
        section = section.partition("\n## ")[0]
        tables = []
        for part in section.split("| Path | Responsibility |\n")[1:]:
            names = []
            for row in MODULE_ROW.findall(part):
                first, *others = re.findall(r"`([^`]+)`", row)
                folder = Path(first).parent
                names += [first, *((folder / name).as_posix() for name in others)]
            tables.append(names)
        return tables


class Wording(unittest.TestCase):
    def test_a_controller_is_never_called_a_gamepad(self):
        """The command line, the profile and the code keep their names."""
        checked = 0
        for path in ROOT.glob("src/**/*.rs"):
            for line in path.read_text(encoding="utf-8").splitlines():
                for words in TEXT.findall(line):
                    checked += "controller" in words.lower()
                    with self.subTest(source=str(path.relative_to(ROOT)), text=words):
                        self.assertNotIn("gamepad", words.lower())
        self.assertGreater(checked, 10)

    def test_preferences_are_named_as_in_the_interface(self):
        sources = ROOT.glob("src/library/**/*.rs")
        interface = "\n".join(path.read_text(encoding="utf-8") for path in sources)
        checked = 0
        for document in documents():
            for place in PREFERENCE.findall(text(document)):
                for name in " ".join(place.split()).split(" → "):
                    checked += 1
                    with self.subTest(document=str(document.relative_to(ROOT)), name=name):
                        self.assertTrue(f'"{name}"' in interface, "no such preference")
        self.assertGreater(checked, 10)


class Tests(unittest.TestCase):
    """A filter that matches nothing succeeds, so a renamed test goes unnoticed."""

    @classmethod
    def setUpClass(cls):
        sources = [*ROOT.glob("src/**/*.rs"), *ROOT.glob("tests/*.rs")]
        code = "\n".join(path.read_text(encoding="utf-8") for path in sources)
        cls.names = "\n".join(re.findall(r"\b(?:fn|mod) (\w+)", code))

    def test_names_in_documents_exist(self):
        for document in documents():
            for name in SENTENCE.findall(document.read_text(encoding="utf-8")):
                with self.subTest(document=str(document.relative_to(ROOT)), name=name):
                    self.assertTrue(name in self.names, "no such test")

    def test_filters_of_cargo_test_match_something(self):
        files = [
            *documents(),
            *ROOT.glob(".github/**/*.yml"),
            *ROOT.glob("tests/*.sh"),
            *ROOT.glob("tests/*.ps1"),
        ]
        checked = 0
        for file in files:
            for command in CARGO_TEST.findall(file.read_text(encoding="utf-8")):
                words = iter(shlex.split(command.replace("\\\n", " ").replace("'", "")))
                for word in words:
                    if word == "--":
                        break
                    if word in WITH_VALUE:
                        value = next(words)
                        if word == "--test":
                            self.assertTrue((ROOT / "tests" / f"{value}.rs").is_file(), value)
                    elif not word.startswith("-"):
                        checked += 1
                        with self.subTest(file=str(file.relative_to(ROOT)), filter=word):
                            self.assertTrue(word.split("::")[-1] in self.names, "no such test")
        self.assertGreater(checked, 5)


class Scripts(unittest.TestCase):
    @unittest.skipUnless((ROOT / ".git").exists(), "only git knows the mode")
    def test_scripts_with_an_interpreter_can_be_run_after_a_checkout(self):
        """Windows does not show the executable bit, so it is easily forgotten."""
        listing = subprocess.run(
            ["git", "ls-files", "-s", "--", "*.sh"],
            cwd=ROOT,
            check=True,
            capture_output=True,
            text=True,
        ).stdout.splitlines()
        if not listing:
            self.skipTest("no script has been added to git yet")
        for entry in listing:
            details, name = entry.split("\t")
            if (ROOT / name).read_bytes().startswith(b"#!"):
                with self.subTest(script=name):
                    self.assertEqual(
                        details.split()[0], "100755", f"run git update-index --chmod=+x {name}"
                    )


if __name__ == "__main__":
    unittest.main()

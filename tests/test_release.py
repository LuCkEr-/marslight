"""Versions, the signed update information, and the workflows that use them."""

import base64
import difflib
import hashlib
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import textwrap
import unittest
from datetime import UTC, datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "packaging"))
import release  # noqa: E402

WORKFLOWS = ROOT / ".github/workflows"
CARGO = """[package]
name = "marslight"
version = "{version}"
rust-version = "1.100"
repository = "https://example.org/marslight"

[dependencies]
other = {{ version = "0.1.0" }}

[dependencies.another]
version = "0.1.0"
"""
LOCK = """[[package]]
name = "another"
version = "0.1.0"

[[package]]
name = "marslight"
version = "{version}"
dependencies = [
 "another",
]
"""
CHANGELOG = """# Changelog

About the format.

## [Unreleased]
{unreleased}{released}"""
METAINFO = """<component>
  <releases>
{released}  </releases>
</component>
"""
RELEASED = (("0.2.0", "2027-01-15"), ("0.1.0", "2026-12-31"))
PACKAGES = {
    "marslight-0.2.0-windows-x86_64-setup.exe": b"setup",
    "Marslight.AppImage": b"image",
    "marslight_0.2.0-1.ubuntu24.04_amd64.deb": b"debian",
}


# What "prepare" changes.
FILES = release.CARGO, release.LOCK, release.CHANGELOG, release.METAINFO


def run(*command, **options):
    return subprocess.run([str(word) for word in command], capture_output=True, **options)


def environment(**extra):
    """Without the variables of a CI job that runs these tests."""
    inherited = {name: value for name, value in os.environ.items() if name[:7] != "GITHUB_"}
    inherited.pop("UPDATE_KEY", None)
    return {**inherited, **extra}


def new_key(algorithm="ed25519"):
    """A private key, and its public key as update-key.pub has it."""
    openssl = release.openssl_program()
    private = run(openssl, "genpkey", "-algorithm", algorithm, check=True).stdout
    public = run(openssl, "pkey", "-pubout", "-outform", "DER", input=private, check=True).stdout
    return private.decode(), base64.b64encode(public[-32:]).decode()


class Project:
    """The files that release.py reads, with a copy of it, in a folder of their own."""

    def __init__(self, folder, version="0.2.0", released=RELEASED, unreleased="\n- A fix.\n"):
        self.folder = Path(folder)
        sections = "".join(f"\n## [{name}] - {day}\n\n- Of {name}.\n" for name, day in released)
        entries = "".join(f'    <release version="{n}" date="{d}"/>\n' for n, d in released)
        self.write(release.CARGO, CARGO.format(version=version))
        self.write(release.LOCK, LOCK.format(version=version))
        self.write(release.CHANGELOG, CHANGELOG.format(unreleased=unreleased, released=sections))
        self.write(release.METAINFO, METAINFO.format(released=entries))
        shutil.copy(ROOT / "packaging/release.py", self.folder / "packaging")

    def write(self, name, text):
        path = self.folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8", newline="")

    def read(self, name):
        return (self.folder / name).read_bytes().decode("utf-8")

    def replace(self, name, old, new):
        assert old in self.read(name)
        self.write(name, self.read(name).replace(old, new))

    def files(self):
        return {name: self.read(name) for name in FILES}

    def run(self, *arguments, **variables):
        script = self.folder / "packaging/release.py"
        command = sys.executable, "-B", script, *arguments
        return run(*command, env=environment(**variables), encoding="utf-8")


class Case(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)

    def succeeds(self, result):
        self.assertEqual((result.returncode, result.stderr), (0, ""), result.stdout)
        return result.stdout

    def fails(self, result, *texts):
        """With a message that has these texts instead of a stack trace."""
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertNotIn("Traceback", result.stderr)
        for text in texts:
            self.assertIn(text, result.stderr)


class Prepare(Case):
    def test_the_first_release_takes_the_version_that_is_already_there(self):
        for step in ([], ["patch"], ["minor"], ["major"]):
            with self.subTest(step=step):
                project = Project(self.folder, version="0.1.0", released=())
                self.assertEqual(self.succeeds(project.run("prepare", *step)), "0.1.0\n")
                self.assertEqual(self.succeeds(project.run("check", "0.1.0")), "0.1.0\n")

    def test_later_releases_raise_the_chosen_number(self):
        released = (("1.2.3", "2027-01-15"),)
        for step, version in (
            ([], "1.2.4"),
            (["patch"], "1.2.4"),
            (["minor"], "1.3.0"),
            (["major"], "2.0.0"),
            (["1.2.10"], "1.2.10"),
        ):
            with self.subTest(step=step):
                project = Project(self.folder, version="1.2.3", released=released)
                self.assertEqual(self.succeeds(project.run("prepare", *step)), f"{version}\n")
                self.assertEqual(self.succeeds(project.run("check", version)), f"{version}\n")

    def test_only_the_version_and_its_entries_change(self):
        project = Project(self.folder, unreleased="\n### Fixed\n\n- A fix.\n")
        before = project.files()
        self.succeeds(project.run("prepare", "0.3.0", "--date", "2027-02-01"))
        after = project.files()
        package = 'name = "marslight"\nversion = '
        for name in (release.CARGO, release.LOCK):
            expected = before[name].replace(f'{package}"0.2.0"', f'{package}"0.3.0"')
            self.assertEqual(after[name], expected)
        heading = "## [Unreleased]\n"
        self.assertEqual(
            after[release.CHANGELOG],
            before[release.CHANGELOG].replace(heading, f"{heading}\n## [0.3.0] - 2027-02-01\n"),
        )
        entry = """  <releases>
    <release version="0.3.0" date="2027-02-01">
      <url type="details">https://example.org/marslight/releases/tag/v0.3.0</url>
    </release>
"""
        self.assertEqual(
            after[release.METAINFO],
            before[release.METAINFO].replace("  <releases>\n", entry),
        )

    def test_the_date_is_that_of_today_in_utc(self):
        days = {datetime.now(UTC).date().isoformat()}
        project = Project(self.folder)
        self.succeeds(project.run("prepare"))
        # Midnight may pass in between.
        days.add(datetime.now(UTC).date().isoformat())
        self.assertIn(re.search(r"\[0\.2\.1\] - (\S+)", project.read(release.CHANGELOG))[1], days)

    def test_a_release_that_cannot_be_right_changes_nothing(self):
        cases = {
            "empty": (dict(unreleased="\n"), [], "no changes under Unreleased"),
            "only a heading": (dict(unreleased="\n### Fixed\n"), [], "no changes"),
            "same version": ({}, ["0.2.0"], "not newer"),
            "older version": ({}, ["0.1.9"], "not newer"),
            "two numbers": ({}, ["0.3"], "X.Y.Z"),
            "pre-release": ({}, ["0.3.0-rc.1"], "X.Y.Z"),
            "with a letter": ({}, ["v0.3.0"], "X.Y.Z"),
            "leading zero": ({}, ["0.03.0"], "X.Y.Z"),
            "date in another form": ({}, ["--date", "20270201"], "YYYY-MM-DD"),
            "day that does not exist": ({}, ["--date", "2027-02-30"], "YYYY-MM-DD"),
            "files disagree": (dict(version="0.3.0"), [], "no section for 0.3.0"),
        }
        for name, (options, arguments, message) in cases.items():
            with self.subTest(name):
                project = Project(self.folder, **options)
                before = project.files()
                self.fails(project.run("prepare", *arguments), message)
                self.assertEqual(project.files(), before)

    def test_damaged_files_are_named_and_stay_as_they_are(self):
        cases = {
            "no unreleased changes": (release.CHANGELOG, "## [Unreleased]", "## Unreleased"),
            "heading without a date": (release.CHANGELOG, " - 2026-12-31", ""),
            "impossible date": (release.CHANGELOG, "2026-12-31", "2026-13-31"),
            "order": (release.CHANGELOG, "[0.1.0]", "[0.2.1]"),
            "Windows line ends": (release.CHANGELOG, "\n", "\r\n"),
            "version of a pre-release": (release.CARGO, "0.2.0", "0.2.0-beta"),
            "no repository": (release.CARGO, "repository = ", "homepage = "),
            "no version": (release.LOCK, '"marslight"', '"moonlight"'),
            "broken XML": (release.METAINFO, "</component>", ""),
            "no list of releases": (release.METAINFO, "  <releases>\n", "  <releases >\n"),
            "list in a comment": (
                release.METAINFO,
                "  <releases>\n",
                "<!--\n  <releases>\n-->\n  <releases>\n",
            ),
        }
        for name, (file, old, new) in cases.items():
            with self.subTest(name):
                project = Project(self.folder)
                project.replace(file, old, new)
                before = project.files()
                self.fails(project.run("prepare"), file)
                self.assertEqual(project.files(), before)

    def test_the_real_files_can_be_released(self):
        project = Project(self.folder)
        for name in FILES:
            shutil.copy(ROOT / name, project.folder / name)
        # Right after a release there is nothing under it.
        heading = "## [Unreleased]\n"
        project.replace(release.CHANGELOG, heading, f"{heading}\n- One more change.\n")
        before = project.files()
        old = self.succeeds(project.run("check")).strip()
        version = self.succeeds(project.run("prepare")).strip()
        self.succeeds(project.run("check", version))
        self.assertIn("- One more change.", self.succeeds(project.run("notes", version)))
        for name, text in project.files().items():
            changes = difflib.unified_diff(before[name].split("\n"), text.split("\n"), n=0)
            removed = [line for line in changes if re.match(r"-(?!-- $)", line.rstrip("\n"))]
            versions = name in (release.CARGO, release.LOCK) and version != old
            self.assertEqual(removed, [f'-version = "{old}"'] if versions else [], name)
        if not shutil.which("appstreamcli"):
            return
        # Software centres read the list of releases.
        checked = run(
            "appstreamcli",
            "validate",
            "--no-net",
            "--override=url-homepage-missing=info",
            project.folder / release.METAINFO,
            encoding="utf-8",
        )
        self.assertEqual(checked.returncode, 0, checked.stdout)


class Check(Case):
    def test_the_files_of_this_repository_agree(self):
        script = ROOT / "packaging/release.py"
        result = run(sys.executable, "-B", script, "check", env=environment(), encoding="utf-8")
        self.assertRegex(self.succeeds(result), r"^\d+\.\d+\.\d+\n$")

    def test_each_file_with_another_version_is_named(self):
        """The builds pass --locked, so an old version in Cargo.lock stops them later."""
        for file in FILES:
            with self.subTest(file=file):
                project = Project(self.folder)
                self.succeeds(project.run("check", "0.2.0"))
                project.replace(file, "0.2.0", "0.2.1")
                for arguments in ([], ["0.2.0"]):
                    result = project.run("check", *arguments)
                    # Without a version, the one in Cargo.toml is taken as right.
                    named = release.LOCK if file == release.CARGO and not arguments else file
                    self.fails(result, f"error: {named}")

    def test_a_changelog_without_releases_is_fine_until_a_version_is_asked_for(self):
        project = Project(self.folder, version="0.1.0", released=())
        self.assertEqual(self.succeeds(project.run("check")), "0.1.0\n")
        self.fails(project.run("check", "0.1.0"), "CHANGELOG.md has no section for 0.1.0")

    def test_problems_become_annotations_on_github(self):
        project = Project(self.folder)
        project.replace(release.LOCK, "0.2.0", "0.2.1")
        project.replace(release.CHANGELOG, "2026-12-31", "2026-12-30")
        result = project.run("check", GITHUB_ACTIONS="true")
        self.assertEqual(result.returncode, 1)
        # Standard output is what the workflow takes as the version.
        self.assertEqual(result.stdout, "")
        lines = result.stderr.splitlines()
        self.assertEqual(len(lines), 2)
        self.assertTrue(lines[0].startswith("::error::Cargo.lock"))
        self.assertTrue(lines[1].startswith("::error::packaging/linux/"))


class Notes(Case):
    def test_they_have_the_changes_of_one_version(self):
        project = Project(self.folder)
        self.assertEqual(self.succeeds(project.run("notes", "0.2.0")), "- Of 0.2.0.\n")
        self.assertEqual(self.succeeds(project.run("notes", "0.1.0")), "- Of 0.1.0.\n")
        self.fails(project.run("notes", "0.3.0"), "CHANGELOG.md has no section for 0.3.0")

    def test_wrapped_lines_are_joined(self):
        """GitHub shows every line break in the text of a release."""
        text = textwrap.dedent("""\
            The first
            paragraph.

            ### Added
            - An entry that goes
              on for two lines.
            - **Another**
              one.
              1. Inside

            | a | b |
            |---|---|

            ```sh
            first
            second
            ```
            The end
            of it.""")
        expected = textwrap.dedent("""\
            The first paragraph.

            ### Added
            - An entry that goes on for two lines.
            - **Another** one.
              1. Inside

            | a | b |
            |---|---|

            ```sh
            first
            second
            ```
            The end of it.""")
        project = Project(self.folder, unreleased=f"\n{text}\n")
        self.succeeds(project.run("prepare", "0.3.0"))
        self.assertEqual(self.succeeds(project.run("notes", "0.3.0")), f"{expected}\n")


class Manifest(Case):
    @classmethod
    def setUpClass(cls):
        cls.old, cls.new, cls.foreign = new_key(), new_key(), new_key()

    def setUp(self):
        super().setUp()
        self.project = Project(self.folder / "project")
        self.packages = self.folder / "packages"
        self.packages.mkdir()
        for name, content in PACKAGES.items():
            (self.packages / name).write_bytes(content)
        self.file = self.packages / "update.toml"
        self.known(self.old)

    def known(self, *keys):
        lines = ["# What these are.", "", *(public for _, public in keys)]
        self.project.write("packaging/update-key.pub", "\n".join(lines) + "\n")

    def sign(self, *keys, **variables):
        text = "".join(private for private, _ in keys)
        return self.project.run("manifest", self.packages, UPDATE_KEY=text, **variables)

    def verify(self, *arguments):
        return self.project.run("verify", self.file, *arguments)

    def test_it_describes_and_signs_every_package(self):
        self.succeeds(self.sign(self.old))
        signature, _, body = self.file.read_bytes().partition(b"\n")
        self.assertRegex(signature, rb"^# signature: [A-Za-z0-9+/]{86}==$")
        expected = ['version = "0.2.0"', 'date = "2027-01-15"']
        for kind, (name, content) in zip(release.PACKAGES, PACKAGES.items()):
            expected += [
                "",
                "[[packages]]",
                f'kind = "{kind}"',
                f'file = "{name}"',
                f"size = {len(content)}",
                f'sha256 = "{hashlib.sha256(content).hexdigest()}"',
            ]
        self.assertEqual(body.decode(), "\n".join(expected) + "\n")
        valid = self.succeeds(self.verify("--packages", self.packages))
        self.assertIn("0.2.0 for windows, appimage, deb-ubuntu24.04", valid)

    def test_a_missing_or_wrong_package_stops_it(self):
        setup, image, debian = PACKAGES
        cases = {
            "no setup program": (setup, None),
            "no AppImage": (image, None),
            "no Debian package": (debian, None),
            "old setup program": (setup, "marslight-0.1.0-windows-x86_64-setup.exe"),
            "old Debian package": (debian, "marslight_0.1.0-1.ubuntu24.04_amd64.deb"),
            "other Ubuntu": (debian, "marslight_0.2.0-1.ubuntu26.04_amd64.deb"),
        }
        for name, (file, other) in cases.items():
            with self.subTest(name):
                content = (self.packages / file).read_bytes()
                (self.packages / file).unlink()
                if other:
                    (self.packages / other).write_bytes(content)
                self.fails(self.sign(self.old), str(self.packages))
                self.assertFalse(self.file.exists())
                (self.packages / file).write_bytes(content)
                if other:
                    (self.packages / other).unlink()

    def test_a_second_version_of_a_package_stops_it(self):
        old = "marslight-0.1.0-windows-x86_64-setup.exe"
        (self.packages / old).write_bytes(b"old")
        self.fails(self.sign(self.old), old)

    def test_an_empty_package_stops_it(self):
        (self.packages / "Marslight.AppImage").write_bytes(b"")
        self.fails(self.sign(self.old), "wrong value")

    def test_a_version_without_changes_is_not_signed(self):
        self.project = Project(self.project.folder, version="0.2.0", released=())
        self.fails(self.sign(self.old), "CHANGELOG.md has no section for 0.2.0")

    def test_a_key_that_installed_copies_do_not_know_signs_nothing(self):
        self.fails(self.sign(self.foreign), "No signature", "update-key.pub")
        self.assertFalse(self.file.exists())

    def test_a_key_is_replaced_by_signing_with_both(self):
        """Copies from before the change know the old key, later ones only the new."""
        self.known(self.old, self.new)
        self.succeeds(self.sign(self.old, self.new))
        self.assertEqual(self.file.read_bytes().count(b"# signature: "), 2)
        for keys in ([self.old], [self.new], [self.foreign, self.new]):
            self.known(*keys)
            self.succeeds(self.verify())
        self.known(self.foreign)
        self.fails(self.verify(), "No signature")

    def test_another_list_of_keys_can_be_named(self):
        keys = self.folder / "keys"
        keys.write_text(self.new[1], encoding="utf-8")
        sign = "manifest", self.packages, "--public-key", keys, "--kind", "appimage"
        self.succeeds(self.project.run(*sign, UPDATE_KEY=self.new[0]))
        self.assertIn("for appimage", self.succeeds(self.verify("--public-key", keys)))
        self.fails(self.verify(), "No signature")

    def test_an_unusable_key_is_refused_without_showing_it(self):
        private = self.old[0]
        cases = {
            "missing": "",
            "something else": "secret words",
            "cut off": private[:60],
            "one of two cut off": private + private[:60],
            "damaged": private.replace("MC4CAQAw", "MC4CAQAx"),
            "another kind": new_key("ed448")[0],
        }
        for name, key in cases.items():
            with self.subTest(name):
                result = self.project.run("manifest", self.packages, UPDATE_KEY=key)
                self.fails(result, "UPDATE_KEY")
                for line in filter(None, key.splitlines()):
                    self.assertNotIn(line, result.stdout + result.stderr)
                self.assertFalse(self.file.exists())

    def test_the_line_ends_of_the_key_do_not_matter(self):
        windows = self.old[0].replace("\n", "\r\n")
        self.succeeds(self.project.run("manifest", self.packages, UPDATE_KEY=windows))

    def test_the_private_key_leaves_nothing_behind(self):
        place = self.folder / "temporary"
        place.mkdir()
        folders = {name: str(place) for name in ("TMPDIR", "TEMP", "TMP")}
        self.succeeds(self.sign(self.old, **folders))
        self.fails(self.sign(self.foreign, **folders))
        self.assertEqual(list(place.iterdir()), [])

    @unittest.skipIf(os.name == "nt", "the stand-in is a shell script")
    def test_openssl_gets_the_private_key_only_as_a_private_file(self):
        log = self.folder / "log"
        stand_in = self.folder / "bin/openssl"
        stand_in.parent.mkdir()
        stand_in.write_text(
            "#!/bin/sh\n"
            f'{{ echo "$@"; env; stat -c "folder %a" "$(dirname "$4")"; }} >> "{log}"\n'
            f'exec "{release.openssl_program()}" "$@"\n'
        )
        stand_in.chmod(stand_in.stat().st_mode | stat.S_IXUSR)
        self.succeeds(self.sign(self.old, PATH=f"{stand_in.parent}:{os.environ['PATH']}"))
        seen = log.read_text()
        self.assertIn("pkeyutl -sign -inkey", seen)
        self.assertIn("folder 700", seen)
        self.assertNotIn("PRIVATE KEY", seen)
        self.assertNotIn(self.old[0].splitlines()[1], seen)

    def test_anything_that_was_changed_is_refused(self):
        self.succeeds(self.sign(self.old))
        signed = self.file.read_bytes()
        cases = {
            "version": (b'version = "0.2.0"', b'version = "0.3.0"'),
            "added line": (b"[[packages]]", b"\n[[packages]]"),
            "line ends": (b"\n", b"\r\n"),
            "signature": (signed[13:20], b"AAAAAAA"),
            "short signature": (b"==\n", b"\n"),
            "no signature": (signed.partition(b"\n")[0] + b"\n", b""),
        }
        for name, (old, new) in cases.items():
            with self.subTest(name):
                self.assertIn(old, signed)
                self.file.write_bytes(signed.replace(old, new, 1))
                self.fails(self.verify(), "ignature")
        self.file.write_bytes(signed)
        self.succeeds(self.verify())

    def test_packages_that_differ_are_named(self):
        self.succeeds(self.sign(self.old))
        setup, image, _ = PACKAGES
        (self.packages / setup).write_bytes(b"SETUP")
        (self.packages / image).unlink()
        self.fails(self.verify("--packages", self.packages), setup, image)

    def signed(self, text):
        """Signs any text, unlike the command."""
        body = text.encode()
        os.environ["UPDATE_KEY"] = self.old[0]
        signature = base64.b64encode(release.sign(body)[0])
        self.file.write_bytes(b"# signature: " + signature + b"\n" + body)

    def test_fields_and_kinds_of_later_versions_are_accepted(self):
        self.succeeds(self.sign(self.old))
        body = self.file.read_text(encoding="utf-8").partition("\n")[2]
        body = body.replace('"windows"', '"windows-arm"')
        self.signed(f'minimum = "0.1.0"\n{body}urgent = true\n')
        self.succeeds(self.verify("--packages", self.packages))

    def test_signed_nonsense_is_refused(self):
        self.succeeds(self.sign(self.old))
        body = self.file.read_text(encoding="utf-8").partition("\n")[2]
        for old, new in (
            ('version = "0.2.0"', ""),
            ('"0.2.0"', '"0.2"'),
            ('"2027-01-15"', '"15.1.2027"'),
            ('"Marslight.AppImage"', '"../Marslight.AppImage"'),
            ('"Marslight.AppImage"', '".Marslight.AppImage"'),
            ("size = 5", "size = -5"),
            ("size = 5", "size = 536870913"),
            ("size = 5", 'size = "5"'),
            ('sha256 = "', 'sha256 = "0'),
            ("[[packages]]", "[[others]]"),
            ("date =", "date"),
            ("# end", "#" * release.MANIFEST_LIMIT),
        ):
            with self.subTest(new=new[:40]):
                self.signed(f"{body}# end\n".replace(old, new))
                self.fails(self.verify(), "The update information")

    def test_the_public_keys_of_the_project_can_be_read(self):
        self.assertGreater(len(release.read_public_keys(release.PUBLIC_KEYS)), 0)


def jobs(workflow):
    """The text of each job. The standard library cannot read YAML."""
    text = (WORKFLOWS / workflow).read_text(encoding="utf-8").partition("\njobs:\n")[2]
    parts = re.split(r"^  ([\w-]+):\n", text, flags=re.MULTILINE)
    return dict(zip(parts[1::2], parts[2::2]))


def scripts(path):
    """The commands of each step, by its name or its number."""
    text = path.read_text(encoding="utf-8")
    found = {}
    for number, step in enumerate(re.split(r"^ +- (?=[\w-]+: )", text, flags=re.MULTILINE)):
        name = re.search(r"^ *name: (.*)$", step, re.MULTILINE)
        block = re.search(r"^( *)run: \|\n((?:\1 .*\n|\n)+)", step, re.MULTILINE)
        line = re.search(r"^ *run: ([^|\n].*)$", step, re.MULTILINE)
        if block or line:
            script = textwrap.dedent(block[2]) if block else line[1]
            found[name[1] if name else number] = script
    return found


class Rules(unittest.TestCase):
    """What keeps the workflows from being misused."""

    def files(self):
        files = sorted((ROOT / ".github").glob("**/*.yml"))
        self.assertGreater(len(files), 4)
        return files

    def test_actions_are_pinned_by_commit(self):
        checked = 0
        for file in self.files():
            for action in re.findall(r"\buses: (.*)", file.read_text(encoding="utf-8")):
                checked += 1
                with self.subTest(file=file.name, action=action):
                    self.assertRegex(action, r"^(\./|[\w./-]+@[0-9a-f]{40} # v\d)")
        self.assertGreater(checked, 15)

    def test_expressions_never_become_part_of_a_script(self):
        """Someone could put commands into a branch name or an input."""
        checked = 0
        for file in self.files():
            for name, script in scripts(file).items():
                checked += 1
                with self.subTest(file=file.name, step=name):
                    self.assertNotIn("${{", script)
        self.assertGreater(checked, 25)

    def test_only_the_job_in_the_protected_environment_gets_the_key(self):
        holders = [
            (file.name, name)
            for file in WORKFLOWS.glob("*.yml")
            for name, text in jobs(file.name).items()
            if "secrets." in text
        ]
        self.assertEqual(holders, [("release.yml", "sign")])
        sign = jobs("release.yml")["sign"]
        self.assertIn("\n    environment: release\n", sign)
        self.assertNotIn("permissions:", sign)

    def test_only_two_jobs_can_write_and_the_publishing_one_runs_no_project_code(self):
        writers = [
            name
            for file in sorted(WORKFLOWS.glob("*.yml"))
            for name, text in jobs(file.name).items()
            if ": write" in text
        ]
        self.assertEqual(writers, ["prepare", "publish"])
        for file in WORKFLOWS.glob("*.yml"):
            head = file.read_text(encoding="utf-8").partition("\njobs:\n")[0]
            with self.subTest(file=file.name):
                self.assertIn("\npermissions:\n  contents: read\n", head)
        publish = jobs("release.yml")["publish"]
        for word in ("actions/checkout", "packaging/", "python", "UPDATE_KEY"):
            self.assertNotIn(word, publish)

    def test_the_tag_of_a_published_release_starts_nothing(self):
        for file in WORKFLOWS.glob("*.yml"):
            head = file.read_text(encoding="utf-8").partition("\njobs:\n")[0]
            with self.subTest(file=file.name):
                self.assertNotRegex(head, r"\btags|\brelease:|\bcreate:")
                # A push without this filter includes tags.
                self.assertEqual("\n  push:\n" in head, "\n    branches: [" in head)

    def test_a_release_does_not_wait_for_the_checks_of_the_same_push(self):
        """A called workflow sees the ref and the event of its caller."""
        groups = {
            name: re.search(r"\n  group: (.*)", (WORKFLOWS / name).read_text(encoding="utf-8"))[1]
            for name in ("ci.yml", "release.yml")
        }
        self.assertIn("${{ github.workflow }}", groups["ci.yml"])
        self.assertNotIn("${{", groups["release.yml"])
        self.assertFalse(groups["release.yml"].startswith("ci-"))


@unittest.skipIf(os.name == "nt", "a bare bash can be the one from WSL")
class Steps(Case):
    """Runs the commands of the workflows as GitHub does, against local folders."""

    def setUp(self):
        super().setUp()
        self.origin = self.folder / "origin"
        self.work = self.folder / "work"
        self.output = self.folder / "output"
        self.summary = self.folder / "summary"
        self.variables = {
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GITHUB_ACTIONS": "true",
            "GITHUB_ACTOR": "someone",
            "GITHUB_ACTOR_ID": "12345",
            "GITHUB_EVENT_NAME": "workflow_dispatch",
            "GITHUB_OUTPUT": str(self.output),
            "GITHUB_REF": "refs/heads/master",
            "GITHUB_REPOSITORY": "owner/marslight",
            "GITHUB_SERVER_URL": "https://github.com",
            "GITHUB_SHA": "0123456789",
            "GITHUB_STEP_SUMMARY": str(self.summary),
            "PYTHONDONTWRITEBYTECODE": "1",
        }

    def git(self, *arguments):
        """In the repository that stands in for the one on GitHub."""
        settings = "-c", "user.name=Tests", "-c", "user.email=tests@example.org"
        command = "git", "-C", self.origin, *settings, *arguments
        result = run(*command, env=environment(**self.variables), encoding="utf-8", check=True)
        return result.stdout.strip()

    def push(self, **project):
        """Puts a new state on master and returns the commit before it."""
        before = "0" * 40
        if self.origin.exists():
            before = self.git("rev-parse", "HEAD")
        else:
            self.origin.mkdir()
            self.git("init", "--quiet", "--initial-branch=master")
        Project(self.origin, **project)
        self.git("add", "--all")
        self.git("commit", "--quiet", "--allow-empty", "--message", "A change")
        return before

    def checkout(self):
        """Only the newest commit, like the checkout action."""
        shutil.rmtree(self.work, ignore_errors=True)
        clone = "git", "clone", "--quiet", "--depth=1", f"file://{self.origin}", self.work
        run(*clone, env=environment(**self.variables), check=True)

    def step(self, workflow, name, folder=None, **variables):
        self.output.write_text("")
        self.summary.write_text("")
        return run(
            "bash",
            "-e",
            "-c",
            scripts(WORKFLOWS / workflow)[name],
            cwd=folder or self.work,
            env=environment(**{**self.variables, **variables}),
            encoding="utf-8",
        )

    def version(self, **variables):
        self.checkout()
        name = "Find out whether there is a version to release"
        return self.step("release.yml", name, **variables)

    def releases(self, version, **variables):
        result = self.version(**variables)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output.read_text(), f"version={version}\n")

    def stops(self, text, **variables):
        """Quietly, because most changes to the changelog are not a release."""
        result = self.version(**variables)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"::notice::{text}", result.stdout)
        self.assertEqual(self.output.read_text(), "")

    def test_the_push_that_adds_a_version_releases_it(self):
        pushed = dict(GITHUB_EVENT_NAME="push")
        first = self.push(version="0.1.0", released=())
        self.stops("The changelog has no version 0.1.0 yet", **pushed, BEFORE=first)
        before = self.push(version="0.1.0", released=RELEASED[1:])
        self.releases("0.1.0", **pushed, BEFORE=before)
        self.git("tag", "v0.1.0")
        # Several commits can arrive at once.
        before = self.push(version="0.2.0", released=RELEASED)
        self.push(unreleased="\n- A later change.\n")
        self.releases("0.2.0", **pushed, BEFORE=before)

    def test_a_later_change_leaves_the_waiting_draft_alone_unless_started_by_hand(self):
        self.push()
        before = self.push(unreleased="\n- A later change.\n")
        self.stops("An earlier push added version 0.2.0", GITHUB_EVENT_NAME="push", BEFORE=before)
        self.releases("0.2.0", BEFORE="")

    def test_a_version_with_a_tag_is_not_released_again(self):
        before = self.push(version="0.1.0", released=RELEASED[1:])
        self.git("tag", "v0.2.0-other")
        self.push()
        self.releases("0.2.0", BEFORE="")
        self.git("tag", "v0.2.0")
        self.stops("Version 0.2.0 is released already", BEFORE="")
        self.stops("Version 0.2.0 is released", GITHUB_EVENT_NAME="push", BEFORE=before)

    def test_what_cannot_be_released_fails_before_anything_is_built(self):
        self.push()
        result = self.version(GITHUB_REF="refs/heads/other")
        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::Releases are made from master", result.stdout)
        # Not knowing the tags is not the same as having none.
        self.checkout()
        self.origin.rename(self.folder / "gone")
        result = self.step("release.yml", "Find out whether there is a version to release")
        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::Could not read the tags", result.stdout)
        (self.folder / "gone").rename(self.origin)
        self.push(version="0.3.0")
        result = self.version()
        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::CHANGELOG.md has no section for 0.3.0", result.stderr)
        self.assertEqual(self.output.read_text(), "")

    def prepare(self, step="patch", version=""):
        self.checkout()
        name = "Set the version and move the changes under it"
        result = self.step("prepare-release.yml", name, STEP=step, VERSION=version)
        if result.returncode:
            return result
        version = self.output.read_text().strip().removeprefix("version=")
        name = "Push the branch and link to its pull request"
        return self.step("prepare-release.yml", name, VERSION=version)

    def test_preparing_pushes_a_commit_of_the_person_who_started_it(self):
        self.push()
        self.succeeds(self.prepare("minor"))
        details = "--format=%an <%ae>%n%cn <%ce>%n%B"
        shown = self.git("show", details, "--name-only", "release/v0.3.0")
        person = "someone <12345+someone@users.noreply.github.com>"
        self.assertEqual(
            shown.split("\n"),
            [person, person, "Release Marslight 0.3.0", "", "", *sorted(FILES)],
        )
        self.assertEqual(self.git("rev-parse", "release/v0.3.0^"), self.git("rev-parse", "master"))
        summary = self.summary.read_text()
        page = "https://github.com/owner/marslight/compare/master...release/v0.3.0?expand=1"
        self.assertIn(f"({page})", summary)
        self.assertIn("- A fix.", summary)

    def test_an_exact_version_wins_over_the_number_to_raise(self):
        self.push()
        self.succeeds(self.prepare("major", "0.2.7"))
        self.assertIn("release/v0.2.7", self.git("branch", "--list", "release/*"))

    def test_a_prepared_branch_is_not_overwritten(self):
        self.push()
        self.succeeds(self.prepare())
        branch = self.git("rev-parse", "release/v0.2.1")
        self.push(unreleased="\n- Another fix.\n")
        result = self.prepare()
        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::The branch release/v0.2.1 exists already", result.stdout)
        self.assertEqual(self.git("rev-parse", "release/v0.2.1"), branch)

    def test_commands_in_an_input_are_not_run(self):
        self.push()
        for version in ("0.3.0; touch run", "$(touch run)", "0.3.0\nversion=9.9.9"):
            with self.subTest(version=version):
                result = self.prepare(version=version)
                self.assertEqual(result.returncode, 1)
                self.assertIn("::error::", result.stderr)
                self.assertFalse((self.work / "run").exists())
                self.assertEqual(self.output.read_text(), "")

    def test_the_signing_steps_produce_the_files_that_are_uploaded(self):
        self.push()
        self.checkout()
        private, public = new_key()
        (self.work / "packaging/update-key.pub").write_text(public)
        packages = self.work / "packages"
        packages.mkdir()
        for name, content in PACKAGES.items():
            (packages / name).write_bytes(content)
        name = "Write the changes for the text of the release"
        self.succeeds(self.step("release.yml", name, VERSION="0.2.0"))
        name = "Describe and sign the packages for installed copies"
        self.succeeds(self.step("release.yml", name, UPDATE_KEY=private))
        files = re.search(r"path: \|\n((?: {12}.*\n)+)", jobs("release.yml")["sign"])[1].split()
        self.assertEqual(files, ["notes.md", "packages/update.toml"])
        self.assertEqual((self.work / "notes.md").read_text(), "- Of 0.2.0.\n")
        self.assertTrue((self.work / "packages/update.toml").is_file())

    def test_a_package_that_does_not_match_its_checksum_stops_the_release(self):
        name = "Collect the checksums"
        for content, expected in ((b"image", 0), (b"IMAGE", 1)):
            with self.subTest(expected=expected):
                self.work.mkdir(exist_ok=True)
                (self.work / "Marslight.AppImage").write_bytes(content)
                line = f"{hashlib.sha256(b'image').hexdigest()}  Marslight.AppImage\n"
                (self.work / "Marslight.AppImage.sha256").write_text(line)
                result = self.step("release.yml", name)
                self.assertEqual(result.returncode, expected)
                self.assertEqual((self.work / "SHA256SUMS").read_text(), line)
                self.assertFalse((self.work / "Marslight.AppImage.sha256").exists())

    def publish(self, *existing):
        """Returns what gh was asked to do, after it listed these releases."""
        shutil.rmtree(self.work, ignore_errors=True)
        (self.work / "packages").mkdir(parents=True)
        (self.work / "packages/Marslight.AppImage").write_bytes(b"image")
        (self.work / "packages/update.toml").write_bytes(b"signed")
        (self.work / "list").write_text("".join(f"{line}\n" for line in existing))
        gh = self.folder / "bin/gh"
        gh.parent.mkdir(exist_ok=True)
        gh.write_text(
            "#!/bin/sh\n"
            'echo "$*" >> log\n'
            'case "$*" in\n'
            '    *per_page*) cat list ;;\n'
            '    *create*) echo https://github.com/owner/marslight/releases/tag/untagged-1 ;;\n'
            "esac\n"
        )
        gh.chmod(gh.stat().st_mode | stat.S_IXUSR)
        name = "Create a draft release to review and publish by hand"
        path = f"{gh.parent}:{os.environ['PATH']}"
        result = self.step(
            "release.yml", name, VERSION="0.2.0", GH_REPO="owner/marslight", PATH=path
        )
        return result, (self.work / "log").read_text().splitlines()[1:]

    def test_a_release_starts_as_a_draft_for_the_commit_that_was_built(self):
        result, asked = self.publish("7 false v0.1.0")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            asked,
            [
                "release create v0.2.0 --draft --target 0123456789 --title Marslight 0.2.0"
                " --notes-file notes.md packages/Marslight.AppImage packages/update.toml"
            ],
        )
        self.assertIn("/releases/tag/untagged-1", self.summary.read_text())

    def test_only_drafts_of_the_same_version_are_replaced(self):
        existing = "9 true v0.2.0", "8 true v0.2.0", "7 true v0.2.01", "6 false v0.1.0"
        result, asked = self.publish(*existing)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            asked[:-1],
            [f"api --method DELETE repos/owner/marslight/releases/{number}" for number in (9, 8)],
        )
        self.assertIn("release create v0.2.0 --draft", asked[-1])

    def test_a_published_release_is_never_touched(self):
        result, asked = self.publish("9 false v0.2.0")
        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::v0.2.0 is published already", result.stdout)
        self.assertEqual(asked, [])


if __name__ == "__main__":
    unittest.main()

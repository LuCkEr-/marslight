"""Versions, the changelog and the signed update information of a release.

docs/releasing.md explains the steps. Needs Python 3.12 or newer, and OpenSSL 3
to sign and to verify.
"""

import argparse
import base64
import binascii
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from datetime import UTC, date, datetime
from pathlib import Path
from xml.etree import ElementTree

ROOT = Path(__file__).resolve().parent.parent
CARGO = "Cargo.toml"
LOCK = "Cargo.lock"
CHANGELOG = "CHANGELOG.md"
METAINFO = "packaging/linux/com.marslight.client.metainfo.xml"
PUBLIC_KEYS = ROOT / "packaging/update-key.pub"

VERSION = re.compile(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)", re.ASCII)
# The version of the package itself, not one of a dependency.
CARGO_VERSION = re.compile(
    r'^(\[package\]\n(?:(?!\[).*\n)*?version = ")([^"\n]*)(?=")', re.MULTILINE
)
LOCK_VERSION = re.compile(
    r'^(\[\[package\]\]\nname = "marslight"\nversion = ")([^"\n]*)(?=")', re.MULTILINE
)
SECTION = re.compile(r"^##(?!#).*$", re.MULTILINE)
RELEASED = re.compile(r"## \[([^\]]*)\] - (\S+)")
RELEASES = re.compile(r"^( *)<releases>\n", re.MULTILINE)

# How the packages of a release are called. The keys are the kinds that
# MARSLIGHT_PACKAGE tells the program.
PACKAGES = {
    "windows": "marslight-{}-windows-x86_64-setup.exe",
    "appimage": "Marslight.AppImage",
    "deb-ubuntu24.04": "marslight_{}-1.ubuntu24.04_amd64.deb",
}
FILE_NAME = re.compile(r"[A-Za-z0-9_-][A-Za-z0-9._-]*")
SIGNATURE = b"# signature: "
# The program refuses anything larger.
MANIFEST_LIMIT = 64 * 1024
PACKAGE_LIMIT = 512 * 1024 * 1024

PRIVATE_KEY = re.compile(
    r"-----BEGIN PRIVATE KEY-----.+?-----END PRIVATE KEY-----", re.DOTALL
)
# What precedes the 32 bytes of an Ed25519 key in the form that OpenSSL reads.
PUBLIC_KEY_HEADER = bytes.fromhex("302a300506032b6570032100")


class Refused(Exception):
    """Carries one text for each problem."""


def main():
    parser = argparse.ArgumentParser(description=__doc__.partition("\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("prepare", help="turn the unreleased changes into a version")
    command.add_argument("step", nargs="?", default="patch", metavar="patch|minor|major|X.Y.Z")
    command.add_argument("--date", help="YYYY-MM-DD instead of today, for tests")
    command = commands.add_parser("check", help="check that all files have the same version")
    command.add_argument("version", nargs="?")
    command = commands.add_parser("notes", help="print the changes of a version")
    command.add_argument("version")
    command = commands.add_parser("manifest", help="write the signed update.toml for the packages")
    command.add_argument("folder", type=Path)
    command.add_argument(
        "--kind", action="append", choices=PACKAGES, help="only this package, for tests"
    )
    command.add_argument("--public-key", type=Path, default=PUBLIC_KEYS)
    command = commands.add_parser("verify", help="check an update.toml")
    command.add_argument("file", type=Path)
    command.add_argument("--packages", type=Path, help="also check the packages in this folder")
    command.add_argument("--public-key", type=Path, default=PUBLIC_KEYS)
    arguments = parser.parse_args()

    # The console of Windows would change the text and the line ends.
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    try:
        match arguments.command:
            case "prepare":
                print(prepare(arguments.step, arguments.date))
            case "check":
                print(check(load(), arguments.version))
            case "notes":
                print(notes(arguments.version))
            case "manifest":
                write_manifest(arguments.folder, arguments.kind or PACKAGES, arguments.public_key)
            case "verify":
                verify(arguments.file, arguments.packages, arguments.public_key)
    except (Refused, OSError) as error:
        problems = error.args if isinstance(error, Refused) else [str(error)]
        for problem in problems:
            print(annotation(problem), file=sys.stderr)
        sys.exit(1)


def annotation(problem):
    if os.environ.get("GITHUB_ACTIONS") != "true":
        return f"error: {problem}"
    for character, code in (("%", "%25"), ("\r", "%0D"), ("\n", "%0A")):
        problem = problem.replace(character, code)
    return f"::error::{problem}"


# Versions


def load():
    texts = {}
    for name in (CARGO, LOCK, CHANGELOG, METAINFO):
        try:
            texts[name] = (ROOT / name).read_bytes().decode("utf-8")
        except UnicodeDecodeError:
            raise Refused(f"{name} is not UTF-8") from None
        if "\r" in texts[name]:
            raise Refused(f"{name} has Windows line ends")
    return texts


def numbers(version):
    return tuple(map(int, version.split(".")))


def is_day(text):
    try:
        # Python also reads other ways to write a date.
        return date.fromisoformat(text).isoformat() == text
    except ValueError:
        return False


def version_in(texts, name, pattern):
    found = pattern.findall(texts[name])
    if len(found) != 1:
        raise Refused(f"{name} has no single version of marslight")
    version = found[0][1]
    if not VERSION.fullmatch(version):
        raise Refused(f"{name} has version {version}, which is not of the form X.Y.Z")
    return version


def changelog(texts):
    """The unreleased changes, and (date, changes) for each version, newest first."""
    text = texts[CHANGELOG]
    headings = list(SECTION.finditer(text))
    if not headings or headings[0][0] != "## [Unreleased]":
        raise Refused(f"{CHANGELOG} does not start with the section ## [Unreleased]")
    ends = [heading.start() for heading in headings[1:]] + [len(text)]
    sections = [text[heading.end() : end] for heading, end in zip(headings, ends)]
    released = {}
    for heading, section in zip(headings[1:], sections[1:]):
        parts = RELEASED.fullmatch(heading[0])
        if not parts or not VERSION.fullmatch(parts[1]) or not is_day(parts[2]):
            raise Refused(
                f"{CHANGELOG} has the heading {heading[0]!r} instead of ## [X.Y.Z] - YYYY-MM-DD"
            )
        if released and numbers(parts[1]) >= numbers(list(released)[-1]):
            raise Refused(f"{CHANGELOG} has {parts[1]} below {list(released)[-1]}")
        released[parts[1]] = parts[2], section
    return sections[0], released


def check(texts, wanted=None):
    """Return the version that all files agree on.

    Before the first release, the changelog and the metadata have no version.
    That is fine unless someone asks for a certain one.
    """
    version = wanted or version_in(texts, CARGO, CARGO_VERSION)
    problems = []
    for name, pattern in ((CARGO, CARGO_VERSION), (LOCK, LOCK_VERSION)):
        found = version_in(texts, name, pattern)
        if found != version:
            problems.append(f"{name} has version {found}, not {version}")
    _, released = changelog(texts)
    if version not in released and (released or wanted):
        problems.append(f"{CHANGELOG} has no section for {version}")
    elif released and next(iter(released)) != version:
        problems.append(f"{CHANGELOG} has a newer version than {version}")

    try:
        entries = ElementTree.fromstring(texts[METAINFO]).findall("releases/release")
    except ElementTree.ParseError as error:
        raise Refused(f"{METAINFO} is not valid XML: {error}") from None
    listed = [(entry.get("version"), entry.get("date")) for entry in entries]
    if listed != [(version, day) for version, (day, _) in released.items()]:
        problems.append(f"{METAINFO} does not list the same versions and dates as {CHANGELOG}")
    if problems:
        raise Refused(*problems)
    return version


def next_version(step, current, released):
    if step in ("patch", "minor", "major"):
        if not released:
            return current
        major, minor, patch = numbers(current)
        return {
            "patch": f"{major}.{minor}.{patch + 1}",
            "minor": f"{major}.{minor + 1}.0",
            "major": f"{major + 1}.0.0",
        }[step]
    if not VERSION.fullmatch(step):
        raise Refused(f"{step} is not patch, minor, major or a version of the form X.Y.Z")
    if released and numbers(step) <= numbers(current):
        raise Refused(f"{step} is not newer than {current}, the last released version")
    return step


def prepare(step, day):
    day = day or datetime.now(UTC).date().isoformat()
    if not is_day(day):
        raise Refused(f"{day} is not a date of the form YYYY-MM-DD")
    texts = load()
    current = check(texts)
    unreleased, released = changelog(texts)
    version = next_version(step, current, released)
    if all(not line.strip() or line.startswith("#") for line in unreleased.splitlines()):
        raise Refused(f"{CHANGELOG} has no changes under Unreleased")
    if not RELEASES.search(texts[METAINFO]):
        raise Refused(f"{METAINFO} has no line <releases> to add the version below")

    try:
        repository = tomllib.loads(texts[CARGO])["package"]["repository"]
    except (KeyError, tomllib.TOMLDecodeError):
        raise Refused(f"{CARGO} does not name the repository") from None
    changed = {
        CARGO: CARGO_VERSION.sub(rf"\g<1>{version}", texts[CARGO]),
        LOCK: LOCK_VERSION.sub(rf"\g<1>{version}", texts[LOCK]),
        CHANGELOG: SECTION.sub(
            f"## [Unreleased]\n\n## [{version}] - {day}", texts[CHANGELOG], count=1
        ),
        METAINFO: RELEASES.sub(
            rf"""\g<0>\1  <release version="{version}" date="{day}">
\1    <url type="details">{repository}/releases/tag/v{version}</url>
\1  </release>
""",
            texts[METAINFO],
            count=1,
        ),
    }
    check(changed, version)
    # Nothing is written before all of it is known to be right.
    for name, text in changed.items():
        (ROOT / name).write_text(text, encoding="utf-8", newline="\n")
    return version


def notes(version):
    _, released = changelog(load())
    if version not in released:
        raise Refused(f"{CHANGELOG} has no section for {version}")
    return unwrapped(released[version][1].strip())


def unwrapped(text):
    """Join wrapped lines, because GitHub keeps line breaks in the text of a release."""
    lines = []
    code = False
    # Whether the next line cannot continue the last one.
    ended = True
    for line in text.splitlines():
        fence = line.lstrip().startswith("```")
        alone = code or fence or re.match(r"\s*(#+\s|\||$)", line)
        if alone or ended or re.match(r"\s*([-*+>]|\d+[.)])\s", line):
            lines.append(line)
        else:
            lines[-1] += f" {line.strip()}"
        ended = bool(alone)
        code ^= fence
    return "\n".join(lines)


# The signed update information


def write_manifest(folder, kinds, public_keys):
    texts = load()
    version = check(texts)
    _, released = changelog(texts)
    if version not in released:
        raise Refused(f"{CHANGELOG} has no section for {version}")
    lines = [f'version = "{version}"', f'date = "{released[version][0]}"']
    for kind in kinds:
        file = find_package(folder, kind, version)
        lines += [
            "",
            "[[packages]]",
            f'kind = "{kind}"',
            f'file = "{file.name}"',
            f"size = {file.stat().st_size}",
            f'sha256 = "{sha256(file)}"',
        ]
    body = "\n".join(lines).encode() + b"\n"
    signatures = [SIGNATURE + base64.b64encode(value) + b"\n" for value in sign(body)]
    manifest = b"".join(signatures) + body
    # Installed copies would refuse a file that does not pass this.
    check_packages(read_manifest(manifest, public_keys), folder)
    (folder / "update.toml").write_bytes(manifest)
    print(f"Signed {folder / 'update.toml'} for {version}")


def find_package(folder, kind, version):
    name = PACKAGES[kind].format(version)
    pattern = PACKAGES[kind].format("*")
    found = sorted(file.name for file in folder.glob(pattern))
    if not found:
        raise Refused(f"{folder} has no {pattern}")
    if found != [name]:
        raise Refused(f"{folder} has {', '.join(found)} instead of only {name}")
    return folder / name


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def verify(path, packages, public_keys):
    manifest = read_manifest(path.read_bytes(), public_keys)
    if packages:
        check_packages(manifest, packages)
    kinds = ", ".join(package["kind"] for package in manifest["packages"])
    print(f"{path} is valid: {manifest['version']} for {kinds}")


def read_manifest(data, public_keys):
    if len(data) > MANIFEST_LIMIT:
        raise Refused("The update information is too large")
    signatures = []
    body = data
    while body.startswith(SIGNATURE):
        line, _, body = body.partition(b"\n")
        signature = decoded(line.removeprefix(SIGNATURE), 64)
        if signature is None:
            raise Refused("The update information has a damaged signature")
        signatures.append(signature)
    keys = read_public_keys(public_keys)
    # One is enough, so that a key can be replaced over two releases.
    if not any(is_signed(body, signature, key) for signature in signatures for key in keys):
        raise Refused(f"No signature of the update information matches a key in {public_keys}")

    try:
        manifest = tomllib.loads(body.decode("utf-8"))
    except ValueError as error:
        raise Refused(f"The update information cannot be read: {error}") from None
    packages = manifest.get("packages")
    valid = (
        VERSION.fullmatch(str(manifest.get("version")))
        and is_day(str(manifest.get("date")))
        and isinstance(packages, list)
        and packages
        and all(is_package(package) for package in packages)
    )
    if not valid:
        raise Refused("The update information has a missing or wrong value")
    return manifest


def is_package(package):
    return (
        isinstance(package, dict)
        and isinstance(package.get("kind"), str)
        and FILE_NAME.fullmatch(str(package.get("file")))
        and type(package.get("size")) is int
        and 0 < package["size"] <= PACKAGE_LIMIT
        and re.fullmatch(r"[0-9a-f]{64}", str(package.get("sha256")))
    )


def check_packages(manifest, folder):
    problems = []
    for package in manifest["packages"]:
        file = folder / package["file"]
        if not file.is_file():
            problems.append(f"{file} is missing")
        elif (file.stat().st_size, sha256(file)) != (package["size"], package["sha256"]):
            problems.append(f"{file} is not the file that the update information describes")
    if problems:
        raise Refused(*problems)


def decoded(text, size):
    try:
        value = base64.b64decode(text, validate=True)
    except (binascii.Error, ValueError):
        return None
    return value if len(value) == size else None


def read_public_keys(path):
    lines = [line.strip() for line in path.read_text(encoding="utf-8").splitlines()]
    keys = [decoded(line, 32) for line in lines if line and not line.startswith("#")]
    if not keys or None in keys:
        raise Refused(f"{path} has a damaged key or none")
    return keys


# Signatures


def sign(body):
    # The programs started below do not need to know it.
    text = os.environ.pop("UPDATE_KEY", "")
    keys = PRIVATE_KEY.findall(text)
    if not keys or len(keys) != text.count("-----BEGIN"):
        raise Refused("UPDATE_KEY has no complete private key. See docs/releasing.md")
    signatures = []
    # Only the current user can read this folder.
    with tempfile.TemporaryDirectory() as folder:
        content, key_file, result = (Path(folder) / name for name in ("content", "key", "result"))
        content.write_bytes(body)
        for number, key in enumerate(keys, 1):
            key_file.write_text(key + "\n", encoding="ascii")
            done = openssl("-sign", "-inkey", key_file, "-in", content, "-out", result)
            # Other kinds of keys sign as well, but with another length.
            if done.returncode or result.stat().st_size != 64:
                raise Refused(
                    f"Key {number} in UPDATE_KEY cannot sign. It has to be an Ed25519 key"
                )
            signatures.append(result.read_bytes())
    return signatures


def is_signed(body, signature, key):
    with tempfile.TemporaryDirectory() as folder:
        content, key_file, value = (Path(folder) / name for name in ("content", "key", "value"))
        content.write_bytes(body)
        key_file.write_bytes(PUBLIC_KEY_HEADER + key)
        value.write_bytes(signature)
        arguments = "-verify", "-pubin", "-keyform", "DER", "-inkey", key_file
        return openssl(*arguments, "-in", content, "-sigfile", value).returncode == 0


def openssl(*arguments):
    program = openssl_program()
    if not program:
        raise Refused("Install OpenSSL 3 to sign and verify the update information")
    return subprocess.run([program, "pkeyutl", *arguments, "-rawin"], capture_output=True)


def openssl_program():
    program = shutil.which("openssl")
    # Git for Windows brings one, but only its own shell has it on PATH.
    if not program and os.name == "nt" and (git := shutil.which("git")):
        place = subprocess.run([git, "--exec-path"], capture_output=True, text=True)
        program = shutil.which("openssl", path=Path(place.stdout.strip()) / "../../bin")
    return program


if __name__ == "__main__":
    main()

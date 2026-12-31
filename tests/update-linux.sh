#!/usr/bin/env bash
# Update the real packages from one version to the next, without GitHub.
#   bash tests/update-linux.sh [build] [appimage] [window] [deb] [system]
# Without a part it runs all but the last. docs/testing.md has the details.
#   build     Both packages in two versions, signed with a throwaway key. The
#             other parts use the ones of the last build.
#   appimage  The AppImage on the command line, as the user who runs this.
#   window    The AppImage with its window, on a private display.
#   deb       The .deb with the real apt-get in a private copy of the system.
#   system    The .deb on this very system, with sudo and the real pkexec. Only
#             for a machine that is thrown away afterwards, as in CI.
set -euo pipefail
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$(cd "$(dirname "$0")/.." && pwd)/target/update-test}"
mkdir -p "$CARGO_TARGET_DIR"
# shellcheck source=tests/update-linux-common.sh
source "$(dirname "$0")/update-linux-common.sh"

need() {
    local tool missing=()
    for tool; do command -v "$tool" > /dev/null || missing+=("$tool"); done
    ((!${#missing[@]})) || fail "Missing ${missing[*]}. docs/testing.md names the packages"
}

build() {
    local source=$work/source step place version
    need cargo cargo-about curl dpkg-shlibdeps mksquashfs nasm openssl python3 rsync
    [[ $(. /etc/os-release && echo "$ID$VERSION_ID") == ubuntu24.04 ]] ||
        fail 'The packages are made for Ubuntu 24.04, so build them there'
    mkdir -p "$source"
    # Only a file with other contents gets a new time, which is what cargo
    # looks at. So a second run builds little, and never misses a change.
    rsync -rlp --checksum --delete --exclude /target --exclude /.git "$repo/" "$source/"
    [[ -s $work/key.pem ]] || (umask 077 && openssl genpkey -algorithm ed25519 -out "$work/key.pem")
    MARSLIGHT_UPDATE_KEY=$(openssl pkey -in "$work/key.pem" -pubout -outform DER | tail -c 32 | base64)
    export MARSLIGHT_UPDATE_KEY
    echo "$MARSLIGHT_UPDATE_KEY" > "$work/key.pub"
    # The optimizer of the release profile takes minutes for each package.
    export CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=256 \
        CARGO_PROFILE_RELEASE_OPT_LEVEL=1
    rm -rf -- "$work/packages" "$work/linux-release"
    for step in patch minor; do
        place=$old
        [[ $step == patch ]] || place=$new
        mkdir -p "$place"
        # A version without changes is refused.
        sed -i 's/^## \[Unreleased\]$/&\n\n- Something new./' "$source/CHANGELOG.md"
        version=$(python3 -B "$source/packaging/release.py" prepare "$step")
        echo "Building $version"
        for script in deb steam-deck; do
            if ! bash "$source/packaging/linux/$script.sh" &> "$work/build.log"; then
                tail -n 60 "$work/build.log" >&2
                fail "$script.sh did not build $version"
            fi
        done
        mv "$work/linux-release/Marslight.AppImage" "$work/linux-release/marslight_$version"-*.deb "$place"
        UPDATE_KEY=$(< "$work/key.pem") python3 -B "$source/packaging/release.py" manifest "$place" \
            --kind appimage --kind "$kind" --public-key "$work/key.pub"
    done
    passed "two versions in $SECONDS s"
}

# As the user who runs this, with the mount helper of the system.
appimage() (
    need curl fusermount3 openssl python3
    make_qa
    place="$qa/Meine Äpps" link=$qa/marslight
    image=$place/Marslight.AppImage
    mkdir "$place"
    install -m750 "$old/Marslight.AppImage" "$image"
    ln -s "$image" "$link"
    untouched=$(digest "$image")
    openssl genpkey -algorithm ed25519 -out "$qa/other.pem"
    refuses() { # TEXT CASE
        answers 1 "$1" "$link" update
        [[ $(digest "$image") == "$untouched" && $(ls -A "$place") == Marslight.AppImage &&
            $("$link" --version) == "marslight $current" ]] || fail "It did not keep the old version: $2"
        passed "the old version stays with $2"
    }

    offer "$new"/{update.toml,Marslight.AppImage}
    serve
    answers 0 "Marslight $next is available. This is $current." "$link" update --check
    [[ $(digest "$image") == "$untouched" ]] || fail 'A check changed the AppImage'
    passed 'a check only tells about the new version'

    describe "$next" appimage "$new/Marslight.AppImage" "$qa/other.pem" > "$qa/release/update.toml"
    refuses 'does not come from the Marslight project' 'the signature of someone else'
    sed 's/^size = .*/size = 1/' "$new/update.toml" > "$qa/release/update.toml"
    refuses 'does not come from the Marslight project' 'a signed file that was changed'
    cp "$new/update.toml" "$qa/release"
    misbehave update.toml missing
    refuses 'There is no update information' 'a missing update.toml'
    behave update.toml
    misbehave Marslight.AppImage missing
    refuses 'Try again later' 'a missing package'
    misbehave Marslight.AppImage cut
    refuses 'The download stopped.' 'a download that breaks off'
    misbehave Marslight.AppImage damage
    refuses 'The downloaded update is damaged' 'a damaged download'
    behave Marslight.AppImage

    printf '#!/bin/sh\necho "GLIBC_9.99 not found" >&2\nexit 1\n' > "$qa/release/Marslight.AppImage"
    describe "$next" appimage "$qa/release/Marslight.AppImage" > "$qa/release/update.toml"
    refuses "Marslight $next does not start on this computer" 'a new version that does not start'
    describe "$next" appimage "$old/Marslight.AppImage" > "$qa/release/update.toml"
    cp "$old/Marslight.AppImage" "$qa/release"
    refuses "Marslight $next does not start on this computer" 'a package that is another version'

    describe 0.0.1 appimage "$old/Marslight.AppImage" > "$qa/release/update.toml"
    answers 0 "Marslight $current is up to date." "$link" update
    passed 'an older version is not offered'

    offer "$new"/{update.toml,Marslight.AppImage}
    if [[ $(id -u) == 0 ]]; then
        echo '  SKIPPED  a folder without write permission, because root can write everywhere'
    else
        chmod a-w "$place"
        refuses "it may not change its folder $place" 'a folder that it may not change'
        chmod u+w "$place"
    fi
    address=$MARSLIGHT_UPDATE_URL
    # Nothing listens on the port for discarding things.
    MARSLIGHT_UPDATE_URL=http://127.0.0.1:9
    refuses 'could not reach the download server' 'a server that does not answer'
    MARSLIGHT_UPDATE_URL=$address

    answers 0 "Marslight $next is installed." "$link" update
    [[ $(digest "$image") == "$(digest "$new/Marslight.AppImage")" ]] || fail 'It is not the new package'
    [[ $(stat -c %a "$image") == 750 ]] || fail 'The new file has other permissions'
    [[ $(readlink "$link") == "$image" ]] || fail 'The link was replaced'
    [[ $(ls -A "$place") == Marslight.AppImage ]] || fail "Something was left behind: $(ls -A "$place")"
    answers 0 "marslight $next" "$link" --version
    passed 'the update replaces the file behind a link and keeps its permissions'
    : > "$qa/requests"
    answers 0 "Marslight $next is up to date." "$link" update
    ! grep -v " marslight/$next\$" "$qa/requests" || fail 'A request says something else than the version'
    ! grep -F .AppImage "$qa/requests" || fail 'It downloaded the package again'
    passed 'the new version is up to date and downloads nothing'

    # Where nothing can mount an AppImage, the user lets it unpack itself.
    install -m750 "$old/Marslight.AppImage" "$image"
    mkdir "$qa/bin"
    ln -s "$(command -v sh)" "$(command -v dirname)" "$qa/bin"
    ! PATH=$qa/bin "$link" --version &> /dev/null || fail 'It can still be mounted'
    answers 0 "Marslight $next is installed." \
        env PATH="$qa/bin" TMPDIR="$qa" "$link" --appimage-extract-and-run update
    answers 0 "marslight $next" "$link" --version
    passed 'an AppImage that cannot be mounted updates itself too'
)

# "Root" of a place of its own. Nothing in there reaches the network, the
# desktop or the system, and everything ends together with this script.
private() (
    need convert import ip openbox python3 tesseract unshare xdotool xdpyinfo Xvfb
    make_qa
    env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin CARGO_TARGET_DIR="$work" QA="$qa" \
        unshare --user --map-root-user --net --mount --pid --fork --kill-child --mount-proc \
        bash "$repo/tests/update-linux-$1.sh"
)

# The packages are installed for real. polkit gives its yes only to the action
# in our policy file, so this also shows that it finds it for our command.
system() (
    need curl python3 setsid sudo
    ! dpkg-query -W marslight &> /dev/null || fail 'Marslight is installed here, and this would remove it'
    make_qa
    rule=/etc/polkit-1/rules.d/00-marslight-update-test.rules
    trap 'status=$?
        sudo rm -f "$rule"
        sudo apt-get purge --yes marslight &> /dev/null || true
        clean_up "$status"' EXIT
    sudo env DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends \
        "$old"/*.deb pkexec &> "$qa/client.log"
    offer "$new"/{update.toml,*.deb}
    serve
    installed() { dpkg-query -W -f '${Version}' marslight; }

    # Without a terminal, nobody can be asked for a password.
    answers 1 'run: sudo /usr/bin/marslight install-update' setsid --wait marslight update
    [[ $(installed) == "$current"-* ]] || fail 'It was installed without a password'
    passed 'without a password nothing happens'
    sudo tee "$rule" > /dev/null <<'RULE'
polkit.addRule(function(action, subject) {
    if (action.id == "com.marslight.client.install-update") return polkit.Result.YES;
});
RULE
    sudo systemctl restart polkit
    ! timeout 20 setsid --wait pkexec /usr/bin/marslight --version &> /dev/null ||
        fail 'The policy lets root run other commands too'
    answers 0 "Marslight $next is installed." setsid --wait marslight update
    [[ $(installed) == "$next"-* && $(marslight --version) == "marslight $next" ]] ||
        fail "Expected $next instead of $(installed)"
    answers 0 "Marslight $next is up to date." marslight update
    passed 'pkexec knows our command and installs the update'
)

parts=("$@")
((${#parts[@]})) || parts=(build appimage window deb)
# The picture of an earlier failure.
rm -f -- "${work:?}/failed.png"
for part in "${parts[@]}"; do
    echo "$part"
    case $part in
        build) build ;;
        appimage) appimage ;;
        window | deb) private "$part" ;;
        system) system ;;
        *) fail "$part is not a part of this test" ;;
    esac
done
echo "The update tests passed in $SECONDS s"

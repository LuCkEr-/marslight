#!/usr/bin/env bash
# The .deb updates itself with the real apt-get and dpkg. tests/update-linux.sh
# starts this as "root" of a user namespace, where they change only copies of
# the system folders. pkexec is a stand-in, because nobody can enter a password.
set -euo pipefail
# shellcheck source=tests/update-linux-common.sh
source "$(dirname "$0")/update-linux-common.sh"
private_place

# apt and dpkg write to files in these, so they are copies.
for folder in etc var/lib/dpkg; do
    mkdir -p "$qa/copy/$folder"
    # Some belong to root alone. No test needs those.
    cp -r --preserve=mode,links,timestamps "/$folder/." "$qa/copy/$folder/" 2> /dev/null || true
    mount --bind "$qa/copy/$folder" "/$folder"
done
# Without lists of packages, apt has nothing to download.
for folder in var/lib/apt var/cache/apt var/log run root; do
    mkdir -p "$qa/copy/$folder"
    mount --bind "$qa/copy/$folder" "/$folder"
done
mkdir -p /var/lib/apt/lists/partial /var/cache/apt/archives/partial /var/log/apt
# In the others, only the folders that get new files have to belong to us.
dpkg-deb --fsys-tarfile "$new"/*.deb | tar -t | grep '/$' | (cd "$qa/copy" && xargs mkdir -p)
for folder in bin share; do
    mkdir -p "$qa/overlay/$folder"
    mount -t overlay overlay \
        -o "lowerdir=/usr/$folder,upperdir=$qa/copy/usr/$folder,workdir=$qa/overlay/$folder,userxattr" \
        "/usr/$folder"
done
# apt cannot change to its own user, because this place has only one.
echo 'APT::Sandbox::User "root";' > /etc/apt/apt.conf.d/99-test

apt_install() {
    DEBIAN_FRONTEND=noninteractive apt-get install --yes "$@" &> "$qa/apt.log" ||
        fail "$(tail "$qa/apt.log")"
}
start_over() {
    apt_install --allow-downgrades --no-install-recommends "$old"/*.deb
    new_profile
}
# The package manager and the program have to agree, and nothing may be left.
expect_installed() {
    [[ $(dpkg-query -W -f '${Version} ${Status}' marslight) == "$1-1~ubuntu24.04 install ok installed" &&
        $(/usr/bin/marslight --version) == "marslight $1" ]] ||
        fail "Expected $1 instead of $(dpkg-query -W -f '${Version} ${Status}' marslight)"
    ! compgen -G '/run/marslight-update-*' > /dev/null || fail 'The private folder of root was left behind'
}
# Put a program in the place of one of the system: replace NAME < SCRIPT
replace() {
    cat > "$qa/program"
    install -m755 "$qa/program" "$qa/copy/program"
    mv -f "$qa/copy/program" "/usr/bin/$1"
}

start_over
expect_installed "$current"
offer "$new"/{update.toml,*.deb}
serve
updates=$MARSLIGHT_CONFIG_DIR/cache/update
package=$(basename "$new"/*.deb)

rm -f /usr/bin/pkexec
by_hand="To install the update yourself, run: sudo /usr/bin/marslight install-update $updates"
answers 1 "$by_hand" marslight update
expect_installed "$current"
answers 0 "Marslight $next is installed." bash -c "${answer##*run: sudo }"
[[ $answer == *'Setting up marslight'* ]] || fail "The command does not say what apt-get did: $answer"
expect_installed "$next"
passed 'without pkexec it names a command that works'

start_over
# Like the real one, it goes to the home of root and passes nothing on.
replace pkexec <<SCRIPT
#!/bin/sh
echo "\$*" >> '$qa/pkexec.log'
[ ! -e '$qa/refuse' ] || exit "\$(cat '$qa/refuse')"
[ ! -e '$qa/meanwhile' ] || . '$qa/meanwhile'
cd /root && exec env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin HOME=/root PKEXEC_UID=1000 "\$@"
SCRIPT
echo 126 > "$qa/refuse"
answers 1 'The update was cancelled.' marslight update
echo 127 > "$qa/refuse"
answers 1 'The system did not allow the update.' marslight update
rm -- "${qa:?}/refuse"
expect_installed "$current"
passed 'without the password nothing happens'

# Another program of the same user waits until Marslight has checked the package.
spoil() { printf x | dd of="$1" bs=1 seek=1000 conv=notrunc 2> /dev/null; }
echo "printf x | dd of='$updates/$package' bs=1 seek=1000 conv=notrunc 2> /dev/null" > "$qa/meanwhile"
answers 1 "The system could not install the update. $by_hand" marslight update
rm -- "${qa:?}/meanwhile"
expect_installed "$current"
answers 1 'damaged' bash -c "${answer##*run: sudo }"
expect_installed "$current"
passed 'a package that changes after the check is not installed, not even by hand'

# Now without Marslight in front: anyone can call the command with any folder.
folder=$qa/hostile
prepare() {
    rm -rf -- "${qa:?}/hostile"
    mkdir "$folder"
    cp "$new"/{update.toml,*.deb} "$folder"
}
refuses() { # TEXT CASE [FOLDER]
    answers 1 "$1" timeout 20 env -i marslight install-update "${3:-$folder}"
    expect_installed "$current"
    passed "root refuses $2"
}
prepare
openssl genpkey -algorithm ed25519 -out "$qa/other.pem"
describe "$next" "$kind" "$new/$package" "$qa/other.pem" > "$folder/update.toml"
refuses 'does not come from the Marslight project' 'the signature of someone else'
sed 's/^version = .*/version = "99.0.0"/' "$new/update.toml" > "$folder/update.toml"
refuses 'does not come from the Marslight project' 'a signed file that was changed'
cp "$old"/{update.toml,*.deb} "$folder"
refuses 'Marslight is up to date.' 'the same version'
describe 0.0.1 "$kind" "$new/$package" > "$folder/update.toml"
refuses 'Marslight is up to date.' 'an older version'
describe "$next" deb-debian13 "$new/$package" > "$folder/update.toml"
refuses 'does not come as the kind of package you have' 'a package for another system'
prepare
spoil "$folder/$package"
refuses 'damaged' 'a package with one other byte'
for file in update.toml "$package"; do
    text='no update information'
    [[ $file == update.toml ]] || text=damaged
    prepare
    ln -sf "$new/$file" "$folder/$file"
    refuses "$text" "a link in the place of $file"
    prepare
    mkfifo "$folder/pipe"
    mv -f "$folder/pipe" "$folder/$file"
    refuses "$text" "a pipe in the place of $file"
done
prepare
cd "$folder"
refuses 'no update information' 'a relative folder' .
cd /
refuses 'no update information' 'a folder that does not exist' "$qa/none"

# apt-get has to read what root checked, not what is in the folder by then.
cp /usr/bin/apt-get "$qa/apt-get"
replace apt-get <<SCRIPT
#!/bin/sh
echo x > '$updates/$package'
exec '$qa/apt-get' "\$@"
SCRIPT
answers 0 "Marslight $next is installed." marslight update
[[ $(< "$updates/$package") == x ]] || fail 'The stand-in for apt-get did not run'
replace apt-get < "$qa/apt-get"
expect_installed "$next"
[[ -z $(dpkg -V marslight) ]] || fail 'The installed files are not the ones of the package'
[[ $(sort -u "$qa/pkexec.log") == "/usr/bin/marslight install-update $updates" ]] ||
    fail 'pkexec got another command'
answers 0 "Marslight $next is up to date." marslight update
passed 'with the password it is installed from a copy that only root can change'

# dpkg must not stop halfway, because no other package could be installed then.
# So it waits in the middle until whoever has started the update is gone.
cp /usr/bin/dpkg-deb "$qa/dpkg-deb"
: > "$qa/go-on"
replace dpkg-deb <<SCRIPT
#!/bin/sh
if [ "\$1" = --fsys-tarfile ]; then
    : > '$qa/unpacking'
    until [ -e '$qa/go-on' ]; do sleep .05; done
fi
exec '$qa/dpkg-deb' "\$@"
SCRIPT
is_unpacking() { [[ -e $qa/unpacking ]]; }
all_have_ended() { ! pgrep -x 'marslight|apt-get|dpkg' > /dev/null; }
for interruption in 'Ctrl+C' 'the end of the program that asked for it'; do
    start_over
    rm -f -- "${qa:?}"/{unpacking,go-on}
    # The background jobs of a script ignore Ctrl+C, unlike those of a terminal.
    env --default-signal=INT setsid marslight update &> "$qa/client.log" &
    client=$!
    within 30 'dpkg does not unpack the update' is_unpacking
    [[ $(dpkg-query -W -f '${Status}' marslight) != 'install ok installed' ]] ||
        fail 'dpkg is not in the middle of its work'
    if [[ $interruption == Ctrl+C ]]; then
        # A terminal sends it to all that belong to the command.
        kill -INT -- "-$client"
    else
        kill -KILL "$client"
    fi
    ! wait "$client" 2> /dev/null || fail 'The update was not interrupted'
    : > "$qa/go-on"
    within 30 'The installation does not end' all_have_ended
    # Ctrl+C also ends the command that would remove its private folder.
    [[ $interruption != Ctrl+C ]] || rm -rf -- /run/marslight-update-*
    expect_installed "$next"
    [[ -z $(dpkg --audit) ]] || fail "$(dpkg --audit)"
    passed "$interruption does not interrupt the installation"
done
replace dpkg-deb < "$qa/dpkg-deb"

start_over
open_display
echo 126 > "$qa/refuse"
open_window marslight
press Install
sleep 1
rm -- "${qa:?}/refuse"
expect_installed "$current"
press Install
press 'Restart to update'
see "Marslight was updated to $next." 30
expect_installed "$next"
close_window
passed 'in the window, two clicks and the password do the same'

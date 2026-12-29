#!/usr/bin/env bash
# Write or verify the local changes to each vendored dependency as a patch
# against its pristine upstream source. Needs bash, git, tar and curl.
#
#   bash vendor/patches/refresh.sh                  rewrite every patch
#   bash vendor/patches/refresh.sh gpui-0.2.2       rewrite only this one
#   bash vendor/patches/refresh.sh --check          fail if a patch is out of date
#
# Both also fail if a changed file does not say so at its top.
#
# Crates are the NAME-VERSION directories in vendor. They come from Cargo's
# download cache or crates.io and must match vendor/patches/SHA256SUMS.
# common-c and its submodules are fetched by commit ID, which git verifies.
# Set MARSLIGHT_UPSTREAM_MIRROR to a directory with clones named
# moonlight-common-c, enet and nanors to work offline.
set -euo pipefail
cd "$(dirname "$0")/../.."
patches=$PWD/vendor/patches

die() { echo "refresh.sh: $*" >&2; exit 1; }

check=0
names=()
for argument in "$@"; do
    if [[ $argument == --check ]]; then
        check=1
    elif [[ -d vendor/$argument && $argument != patches ]]; then
        names+=("$argument")
    else
        die "vendor/$argument does not exist"
    fi
done
if ((${#names[@]} == 0)); then
    for tree in vendor/*/; do
        name=$(basename "$tree")
        [[ $name == patches ]] || names+=("$name")
    done
fi

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

# Ignore the user's diff settings, so the same trees always give the same patch.
# The ceiling keeps git from finding a repository above the temporary directory.
export GIT_CEILING_DIRECTORIES="$work" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL="$work/gitconfig"
: > "$GIT_CONFIG_GLOBAL"

fetch_crate() {
    local file=$1.crate into=$2 crate=${1%-*} cached
    for cached in "${CARGO_HOME:-$HOME/.cargo}"/registry/cache/*/"$file"; do
        if [[ -f $cached ]]; then cp "$cached" "$work/$file"; break; fi
    done
    [[ -f $work/$file ]] ||
        curl -fsSL --retry 3 -o "$work/$file" "https://static.crates.io/crates/$crate/$file"
    grep -F "  $file" "$patches/SHA256SUMS" > "$work/expected" ||
        die "add the checksum of $file to vendor/patches/SHA256SUMS"
    (cd "$work" && sha256sum --check --quiet expected) || die "$file does not match its checksum"
    tar -xzf "$work/$file" -C "$into" --strip-components=1
}

fetch_commit() {
    local name=$1 url=$2 commit=$3 into=$4 repo="$work/$1.git"
    mkdir -p "$into"
    if [[ -n ${MARSLIGHT_UPSTREAM_MIRROR:-} ]]; then url="$MARSLIGHT_UPSTREAM_MIRROR/$name"; fi
    git init -q --bare "$repo"
    git -C "$repo" fetch -q --depth 1 "$url" "$commit"
    git -C "$repo" archive "$commit" | tar -x -C "$into"
}

for name in "${names[@]}"; do
    tree="vendor/$name"
    upstream="$work/$name/a" vendored="$work/$name/b" patch="$patches/$name.patch"
    if ((check)) && [[ ! -f $patch ]]; then
        die "$name.patch is missing. Run bash vendor/patches/refresh.sh $name"
    fi
    mkdir -p "$upstream" "$vendored"
    if [[ $name == moonlight-common-c ]]; then
        source='moonlight-common-c 94c65fd364d1 with enet 98dbb897ac4a and nanors a9b1636f9c98'
        fetch_commit moonlight-common-c https://github.com/moonlight-stream/moonlight-common-c.git \
            94c65fd364d17b223f00a8763c9a5d94a66cb8dd "$upstream"
        fetch_commit enet https://github.com/cgutman/enet.git \
            98dbb897ac4a7208038e0782cddedf89dcf0723a "$upstream/enet"
        fetch_commit nanors https://github.com/sleepybishop/nanors.git \
            a9b1636f9c98dbfdd0daeaf6982ccd24d1c30f29 "$upstream/nanors"
    else
        source="${name%-*} ${name##*-} from crates.io"
        fetch_crate "$name" "$upstream"
    fi

    # Compare tracked files, so build output cannot leak into a patch. A new
    # file must therefore be added to git first.
    git ls-files -z -- "$tree" | tar --null -T - -cf - | tar -x -C "$vendored" --strip-components=2
    # Ignore line endings, which can differ in an older checkout, and modes: a
    # Windows drive mounted in WSL marks every file as executable.
    find "$upstream" "$vendored" -type f -exec chmod 644 {} + -exec sed -i 's/\r$//' {} +
    # Upstream files that were never vendored are listed, not deleted, by the patch.
    omitted=()
    while IFS= read -r -d '' file; do
        if [[ ! -e $vendored/$file ]]; then
            omitted+=("$file")
            rm "$upstream/$file"
        fi
    done < <(cd "$upstream" && find . -type f -printf '%P\0' | LC_ALL=C sort -z)
    find "$upstream" -type d -empty -delete

    # The licences ask for this, and so does anyone who reads a single file.
    unmarked=()
    while IFS= read -r -d '' file; do
        head -n 2 "$work/$name/$file" | grep -Fq 'Modified for Marslight' ||
            unmarked+=("$tree/${file#b/}")
    done < <(cd "$work/$name" && git diff --no-index --no-renames --diff-filter=M --name-only -z a b)
    if ((${#unmarked[@]})); then
        printf '%s\n' "${unmarked[@]}" >&2
        die 'the files above are changed. Start each with "Modified for Marslight, YEAR. See VENDOR_NOTICES.md." in a comment'
    fi

    if ((check)); then
        git -C "$upstream" apply --whitespace=nowarn "$patch" ||
            die "$name.patch does not apply to $source"
        diff -r "$upstream" "$vendored" ||
            die "$tree has changes that $name.patch lacks. Run bash vendor/patches/refresh.sh $name"
        echo "$name.patch matches $tree"
        continue
    fi
    {
        echo "Marslight changes to $source."
        echo "Apply with: git apply --directory=$tree vendor/patches/$name.patch"
        if ((${#omitted[@]})); then
            printf 'Not vendored:\n'
            # One line for a directory that is missing completely.
            for file in "${omitted[@]}"; do
                top=${file%%/*}
                if [[ $file == */* && ! -e $vendored/$top ]]; then echo "  $top/"; else echo "  $file"; fi
            done | LC_ALL=C sort -u
        fi
        echo
        # Exit status 1 only means that the trees differ.
        (cd "$work/$name" && git diff --no-index --no-color --no-renames --full-index --no-prefix a b) || (($? == 1))
    } > "$patch"
    echo "Wrote vendor/patches/$name.patch"
done

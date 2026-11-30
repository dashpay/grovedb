#!/usr/bin/env bash
# Records the golden corpus from the engine it is pinned to, with the test
# kit of this checkout.
#
#   record-at-pin.sh DIR                  the standard scale, into DIR
#   record-at-pin.sh DIR --reference      the reference scale
#   record-at-pin.sh DIR --grove-version N
#                                         one grove version, from its pin
#   record-at-pin.sh DIR --only NAME ...  any arguments of `lignin-golden
#                                         record` follow the directory
#
# DIR is a corpus directory: this checkout's `lignin-testkit/corpus` to add
# to the corpus, any other to compare a recording with it.
#
# The traces of a grove version name the commit of the engine they were
# recorded from, and not every grove version has the same: grove versions 1
# to 5 are pinned to a commit of `develop`, which has no grove version 6,
# and grove version 6 to a commit of its own. So the script records each
# grove version from the commit its traces name:
#
# - with `--grove-version N`, that grove version, from its pin;
# - without it, every grove version: one worktree and one build for each
#   pin, in which the grove versions of that pin are recorded one after
#   another;
# - with $LIGNIN_PIN, from that commit and with the arguments as they are.
#
# For a pin the script makes a detached worktree of the pinned commit and
# gives it the workspace manifest and the LigninDB crates of this checkout,
# as they are committed, and its `Cargo.lock`. What it does then depends on
# the pinned engine:
#
# - one that has no LigninDB engine (GroveDB there has no feature
#   `lignin_storage`): of the LigninDB crates, the worktree's workspace
#   lists only lignin-testkit as a member, and the script takes out of the
#   worktree's copy of `lignin-testkit/Cargo.toml` what the pinned engine
#   cannot resolve;
# - one that has it: the workspace and the manifest stay as this checkout
#   has them. The pinned GroveDB is then built against the LigninDB crates
#   of this checkout.
#
# It records there and removes the worktree. It exits with what `record`
# exits with. When it stops before recording it says why, and exits with 2
# or with what git or Cargo exited with.
#
# The worktree and its build are under $LIGNIN_PIN_WORK (default:
# target/record-at-pin), for one run at a time; the build is kept for the
# next run.
# shellcheck disable=SC2016
set -euo pipefail

fail() {
    echo "record-at-pin: $1" >&2
    shift
    [ $# -eq 0 ] || printf '%s\n' "$@" >&2
    exit 2
}

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(git -C "$here" rev-parse --show-toplevel)
testkit=lignin-testkit/Cargo.toml

case "${1:-}" in
"" | -*) fail "usage: record-at-pin.sh DIR [arguments of \`lignin-golden record\`]" ;;
esac
mkdir -p "$1"
into=$(cd "$1" && pwd)
shift

# The grove version asked for among the arguments of `record`, if any.
asked=
previous=
for argument in "$@"; do
    [ "$previous" = --grove-version ] && asked=$argument
    previous=$argument
done

# What this run records: a line for each pin, the commit and then the grove
# versions to record from it. No grove version stands for the arguments as
# they were given.
recordings=
if [ -n "${LIGNIN_PIN:-}" ]; then
    recordings=$LIGNIN_PIN
else
    # The grove version and the engine commit of each trace, from its
    # header: `grove-version` is its fourth line and `engine` its fifth.
    named=$(find "$here" -name '*.trace' -exec \
        awk 'FNR == 4 { version = $2 } FNR == 5 { print version, $2; nextfile }' {} + | sort -u | sort -n)
    [ -n "$named" ] || fail "no trace under $here names an engine commit." \
        "Say which to record from with LIGNIN_PIN=<commit>."
    if [ -n "$asked" ]; then
        named=$(awk -v asked="$asked" '$1 == asked' <<<"$named")
        [ -n "$named" ] || fail "no trace of grove version $asked under $here names an engine commit." \
            "Say which to record from with LIGNIN_PIN=<commit>."
    fi
    twice=$(awk '{ print $1 }' <<<"$named" | uniq -d)
    [ -z "$twice" ] || fail \
        "the traces of a grove version under $here name more than one engine commit (grove version, commit):" \
        "$named" "Say which to record from with LIGNIN_PIN=<commit>."
    if [ -n "$asked" ] || [ "$(awk '{ print $2 }' <<<"$named" | sort -u | grep -c .)" = 1 ]; then
        # One pin, and the arguments say what to record from it.
        recordings=$(awk 'NR == 1 { print $2 }' <<<"$named")
    else
        # A line for each pin, in the order of its first grove version.
        recordings=$(awk '
            !($2 in versions) { pins[++count] = $2 }
            { versions[$2] = versions[$2] " " $1 }
            END { for (pin = 1; pin <= count; pin++) print pins[pin] versions[pins[pin]] }' <<<"$named")
    fi
fi
head=$(git -C "$repo" rev-parse HEAD)

# The members of the workspace manifest on standard input, one a line.
members_of() {
    { echo && cat; } | sed 's/#.*//' | tr '\n' ' ' |
        sed -n 's/.*[[:space:]]members[[:space:]]*=[[:space:]]*\[\([^]]*\)\].*/\1/p' |
        tr -d '"[:space:]' | tr ',' '\n' | grep .
}

members=$(git -C "$repo" show "$head:Cargo.toml" | members_of) ||
    fail "the workspace manifest of $head lists no members"
taken=(Cargo.toml)
engine=()
lignin=()
while read -r member; do
    case $member in
    lignin*) taken+=("$member") lignin+=("$member") ;;
    *) engine+=("$member") ;;
    esac
done <<<"$members"
[[ " ${lignin[*]} " == *" lignin-testkit "* ]] ||
    fail "the workspace manifest of $head does not list lignin-testkit among its members"

changed=$(git -C "$repo" status --porcelain -- "${taken[@]}" ':(exclude)lignin-testkit/corpus')
[ -z "$changed" ] || fail \
    "the recording takes these as they are committed, and they have changes that are not:" "$changed"
[ -e "$repo/Cargo.lock" ] || fail \
    "this checkout has no Cargo.lock: build it once (cargo check -p lignin-testkit)," \
    "so that the pinned engine is built with the versions of the dependencies this checkout is built with"

work=${LIGNIN_PIN_WORK:-$repo/target/record-at-pin}
mkdir -p "$work"
work=$(cd "$work" && pwd)
worktree=$work/worktree
mkdir "$work/lock" 2>/dev/null || fail \
    "another run of this script is using $work." \
    "If none is, one was killed: remove $work/lock."
leave() {
    status=$?
    cd "$repo" || true
    if [ -e "$worktree" ]; then
        git worktree remove --force "$worktree" ||
            echo "record-at-pin: $worktree could not be removed" >&2
    fi
    rmdir "$work/lock" || true
    exit "$status"
}
trap leave EXIT
export CARGO_TARGET_DIR=$work/target

version_of() {
    sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$1" | sed -n 1p
}

# The worktree of the engine at commit $1, with the workspace manifest and
# the LigninDB crates of this checkout, ready to build the test kit.
lay_out() {
    local pin=$1 member
    for member in "${engine[@]}"; do
        git -C "$repo" cat-file -e "$pin:$member/Cargo.toml" 2>/dev/null || fail \
            "the workspace member $member is not a LigninDB crate and is not in the pinned commit $pin:" \
            "the engine of this checkout is not the pinned one"
    done
    cd "$repo"
    if [ -e "$worktree" ]; then
        git -C "$repo" worktree remove --force "$worktree" ||
            fail "$worktree is in the way and git could not remove it"
    fi
    git -C "$repo" worktree add --force --quiet --detach "$worktree" "$pin"
    git -C "$worktree" checkout --quiet "$head" -- "${taken[@]}"
    cp "$repo/Cargo.lock" "$worktree/Cargo.lock"

    # The LigninDB crates carry the version of the workspace they are
    # committed in, and ask the GroveDB crates and each other for it. The
    # pinned engine can be of an earlier release, and then Cargo selects no
    # version for what the test kit asks. The worktree's copies of their
    # manifests are given the pinned engine's version, for themselves and for
    # what they ask. Nothing recorded holds a version of a crate.
    local ours theirs dotted
    ours=$(version_of "$worktree/$testkit")
    theirs=$(version_of "$worktree/grovedb/Cargo.toml")
    [ -n "$ours" ] && [ -n "$theirs" ] || fail \
        "the version of the test kit ($ours) or of the pinned engine ($theirs) could not be read from its manifest"
    if [ "$ours" != "$theirs" ]; then
        dotted=$(printf '%s' "$ours" | sed 's/\./\\./g')
        for member in "${lignin[@]}"; do
            sed "s/\"$dotted\"/\"$theirs\"/g" "$worktree/$member/Cargo.toml" > "$worktree/$member/Cargo.toml.pinned"
            mv "$worktree/$member/Cargo.toml.pinned" "$worktree/$member/Cargo.toml"
        done
        echo "record-at-pin: the LigninDB crates are at $ours and the pinned engine at $theirs:" \
            "the worktree's copies of their manifests say $theirs" >&2
    fi

    # A pinned engine that has the LigninDB engine gives the test kit all it
    # asks for: the workspace and the manifest of this checkout stand. The
    # sign of it is the feature by which GroveDB and Merk take that engine.
    if grep -q '^lignin_storage[[:space:]]*=' "$worktree/grovedb/Cargo.toml" &&
        grep -q '^lignin_storage[[:space:]]*=' "$worktree/merk/Cargo.toml"; then
        echo "record-at-pin: the engine at $pin has the LigninDB engine:" \
            "the workspace and the manifest of the test kit are those of $head" >&2
    else
        without_the_lignindb_engine
    fi

    cd "$worktree"
    local unresolved dependency
    if ! unresolved=$(cargo metadata --format-version 1 2>&1 >/dev/null); then
        dependency=$(sed -n \
            -e 's/.*failed to select a version for `\([^`]*\)`.*/\1/p' \
            -e 's/.*failed to select a version for the requirement `\([^ `]*\).*/\1/p' \
            -e 's/.*failed to get `\([^`]*\)` as a dependency.*/\1/p' \
            -e 's/.*failed to load manifest for dependency `\([^`]*\)`.*/\1/p' \
            -e 's/.*failed to load source for dependency `\([^`]*\)`.*/\1/p' \
            -e 's/.*no matching package named `\([^`]*\)` found.*/\1/p' <<<"$unresolved")
        dependency=${dependency%%$'\n'*}
        fail "the workspace does not resolve against the pinned engine $pin." \
            "The dependency Cargo could not resolve: ${dependency:-see below}." \
            "For a pinned engine without the LigninDB engine this script lists only lignin-testkit among" \
            "the LigninDB members and takes out of the pinned copy of $testkit only the lines that ask" \
            "grovedb and grovedb-merk for \`lignin_storage\` and the line that asks for lignin-tools with" \
            "\`migrate\`; for one that has it, it changes neither. What else the pinned engine cannot give" \
            "has to be added to it." \
            "Cargo said:" "$unresolved"
    fi
}

# What the worktree of a pinned engine that has no LigninDB engine needs
# before Cargo can resolve it.
without_the_lignindb_engine() {
    # The recording builds the test kit alone. Of the LigninDB crates, the
    # worktree's workspace lists only lignin-testkit as a member; the others
    # are in it as the test kit's path dependencies, or not at all. A LigninDB
    # crate the test kit does not depend on there may ask of the pinned engine
    # what it does not have, as lignin-tools asks Merk for `lignin_storage`:
    # the one line by which the test kit asks for lignin-tools is taken out
    # below.
    local kept=("${engine[@]}" lignin-testkit) left_out=() member list found
    for member in "${lignin[@]}"; do
        [ "$member" = lignin-testkit ] || left_out+=("$member")
    done
    list=$(printf '"%s", ' "${kept[@]}")
    awk -v list="${list%, }" '
        !done && /^[[:space:]]*members[[:space:]]*=[[:space:]]*\[/ {
            inside = 1
            print "members = [" list "]"
        }
        inside { if (/\]/) { inside = 0; done = 1 }; next }
        { print }' "$worktree/Cargo.toml" > "$worktree/Cargo.toml.pinned"
    mv "$worktree/Cargo.toml.pinned" "$worktree/Cargo.toml"
    [ "$(members_of < "$worktree/Cargo.toml" | sort)" = "$(printf '%s\n' "${kept[@]}" | sort)" ] || fail \
        "the members of the worktree's workspace manifest did not come out as" "${kept[@]}" \
        "The manifest of $head lists them in a form this script does not read: bring it up to date."
    [ ${#left_out[@]} -eq 0 ] ||
        echo "record-at-pin: not listed as members of the worktree's workspace, which has them" \
            "only as path dependencies of lignin-testkit, if at all: ${left_out[*]}" >&2

    # GroveDB and Merk at such a pin have no feature `lignin_storage`. The
    # replay through the LigninDB node store (tests/merk_store.rs) asks Merk
    # for it, and the engine crash campaign (src/crash/engine) asks both: in a
    # table of its own, [target.'cfg(all())'.dependencies], so that each
    # asking is a line that can go. The tests of the migrator
    # (tests/migrate.rs) ask for lignin-tools with its feature `migrate`, and
    # with that feature the tool asks GroveDB for `lignin_storage`. Cargo
    # resolves every dependency of a member whatever is built.
    local asks='/^\[/ { section = $0 }
        { asked = ((section == "[dev-dependencies]" || section == "[target.'"'"'cfg(all())'"'"'.dependencies]") &&
            /^grovedb(-merk)?[ =]/ && /"lignin_storage"/) ||
            (section == "[dev-dependencies]" && /^lignin-tools[ =]/ && /"migrate"/) }'
    found=$(awk "$asks asked { found++ } END { print found + 0 }" "$worktree/$testkit")
    [ "$found" = 4 ] || fail \
        "expected four lines of $testkit that ask of the pinned engine what it does not have. Three ask" \
        "for the feature \`lignin_storage\`: grovedb-merk under [dev-dependencies], and grovedb and" \
        "grovedb-merk under [target.'cfg(all())'.dependencies]. One asks for lignin-tools with its feature" \
        "\`migrate\`, under [dev-dependencies]: with it the tool asks grovedb for \`lignin_storage\`." \
        "Found $found." \
        "The manifest has changed: see what it asks of the pinned engine now, and bring this script" \
        "and the section of the README that names it up to date."
    awk "$asks !asked" "$worktree/$testkit" > "$worktree/$testkit.pinned"
    mv "$worktree/$testkit.pinned" "$worktree/$testkit"
}

# The list is read on a descriptor of its own: what is run below has the
# standard input of the script.
while read -r named versions <&3; do
    pin=$(git -C "$repo" rev-parse --verify --quiet "$named^{commit}") ||
        fail "the pinned commit $named is not in this repository: fetch it"
    lay_out "$pin"
    if [ -z "$versions" ]; then
        echo "recording from the engine at $pin with the test kit of $head into $into" >&2
        cargo run --release -p lignin-testkit --bin lignin-golden -- record --corpus "$into" "$@"
    else
        for version in $versions; do
            echo "recording grove version $version from the engine at $pin with the test kit of $head into $into" >&2
            cargo run --release -p lignin-testkit --bin lignin-golden -- \
                record --corpus "$into" --grove-version "$version" "$@"
        done
    fi
done 3<<<"$recordings"

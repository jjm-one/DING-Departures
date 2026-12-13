#!/bin/sh
# SPDX-License-Identifier: LGPL-3.0-only
# Write the Rust dependency licenses and notices for a service or the browser app.
# Usage: sh scripts/collect-licenses.sh SERVICE OUTPUT [PACKAGE [TARGET]]
# Run from the repository root with Cargo, rustc, and jq available.
# PACKAGE defaults to ding-departures with the SERVICE Cargo feature.
# TARGET defaults to the compiler host triple. Set wasm32-unknown-unknown for the browser.
# OUTPUT is overwritten with the sorted dependency notices.

set -eu

service=$1
output=$2
package=${3:-ding-departures}
target=${4:-$(rustc -vV | sed -n 's/^host: //p')}
metadata=$(mktemp)
used=$(mktemp)
trap 'rm -f "$metadata" "$used"' EXIT HUP INT TERM
if [ "$package" = ding-departures ]; then
    features="--no-default-features --features $service"
else
    features=""
fi
# Resolve the selected package, features, and target before reading the license files.
# shellcheck disable=SC2086
cargo tree --locked -p "$package" $features --target "$target" -e normal,build \
    --prefix none --format '{p}' | awk '{ print $1 " " $2 }' | sort -u > "$used"
cargo metadata --locked --format-version 1 > "$metadata"

{
    printf 'Rust dependency notices for DING Departures (%s)\n\n' "$service"
    jq -r --rawfile used "$used" '
      ($used | split("\n")) as $used
      | .packages | sort_by(.name, .version)[] | select(.source != null)
      | select(("\(.name) v\(.version)") as $key | $used | index($key))
      | [.name, .version, (.license // "See license file"), .manifest_path, (.license_file // "-")]
      | join("|")
    ' "$metadata" |
    while IFS='|' read -r name version license manifest explicit; do
        directory=${manifest%/*}
        printf '\n=== %s %s | %s ===\n' "$name" "$version" "$license"
        {
            if [ "$explicit" != "-" ]; then
                case "$explicit" in
                    /*) printf '%s\n' "$explicit" ;;
                    *) printf '%s/%s\n' "$directory" "$explicit" ;;
                esac
            fi
            find "$directory" -maxdepth 2 -type f \( -iname 'license*' -o -iname 'licence*' \
              -o -iname 'copying*' -o -iname 'copyright*' -o -iname 'notice*' -o -iname 'unlicense*' \)
        } | LC_ALL=C sort -u |
        while IFS= read -r notice; do
            if [ -f "$notice" ]; then
                printf '\n--- %s ---\n' "${notice#"$directory"/}"
                cat "$notice"
                printf '\n'
            fi
        done
    done
} > "$output"

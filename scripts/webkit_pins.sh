#!/usr/bin/env bash
# Reads javascriptcore/sys/webkit-ref and compares it with the pinned rows in
# javascriptcore/sys/webkit-artifacts.tsv.
#
#   webkit_pins.sh commit    print the WebKit commit
#   webkit_pins.sh tag       print the release tag the pins must use
#   webkit_pins.sh targets   print every supported target, one per line
#   webkit_pins.sh stale     print the targets whose row is missing or not on the tag
#   webkit_pins.sh check     fail unless every target is pinned to the tag
#   webkit_pins.sh pin ROW.. replace each ROW's target line in the TSV
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ref_file="$root/javascriptcore/sys/webkit-ref"
tsv="$root/javascriptcore/sys/webkit-artifacts.tsv"

# Keep in sync with the build matrix in .github/workflows/build-jsc-artifacts.yml.
TARGETS=(
  aarch64-apple-darwin
  x86_64-apple-darwin
  x86_64-pc-windows-msvc
  x86_64-unknown-linux-gnu
)

field() {
  local value
  value="$(sed -n "s/^$1=//p" "$ref_file" | tr -d '\r[:space:]')"
  [[ -n "$value" ]] || { echo "webkit-ref: no $1=" >&2; exit 1; }
  printf '%s' "$value"
}

commit="$(field commit)"
revision="$(field revision)"
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || { echo "webkit-ref: commit must be a full lowercase 40-hex sha, got '$commit'" >&2; exit 1; }
[[ "$revision" =~ ^[0-9A-Za-z.]+$ ]] || { echo "webkit-ref: revision must match [0-9A-Za-z.]+, got '$revision'" >&2; exit 1; }
tag="jsc-artifacts-webkit-${commit:0:12}-$revision"

# The tag pinned for a target, or nothing.
pinned_tag() {
  awk -v t="$1" '$0 !~ /^[[:space:]]*#/ && $1 == t { print $2; exit }' "$tsv"
}

stale() {
  local target
  for target in "${TARGETS[@]}"; do
    [[ "$(pinned_tag "$target")" == "$tag" ]] || echo "$target"
  done
}

case "${1:-}" in
  commit) echo "$commit" ;;
  tag) echo "$tag" ;;
  targets) printf '%s\n' "${TARGETS[@]}" ;;
  stale) stale ;;
  check)
    missing="$(stale)"
    if [[ -n "$missing" ]]; then
      echo "webkit-artifacts.tsv is not pinned to $tag (javascriptcore/sys/webkit-ref) for:" >&2
      sed 's/^/  /' <<< "$missing" >&2
      echo "The \"Build JSC artifacts\" workflow builds them and commits the rows to the pull request that changes webkit-ref." >&2
      exit 1
    fi
    echo "all ${#TARGETS[@]} targets pinned to $tag"
    ;;
  pin)
    shift
    declare -A rows=()
    while read -r target row_tag file sha; do
      [[ -z "$target" || "$target" == \#* ]] && continue
      rows[$target]="$target $row_tag $file $sha"
    done < "$tsv"
    for row in "$@"; do
      read -r target row_tag file sha <<< "$row"
      [[ " ${TARGETS[*]} " == *" $target "* && "$row_tag" == "$tag" && -n "$file" && "$sha" =~ ^[0-9a-f]{64}$ ]] \
        || { echo "bad row for $tag: '$row'" >&2; exit 1; }
      rows[$target]="$row"
    done
    {
      grep -E '^[[:space:]]*(#|$)' "$tsv"
      for target in "${TARGETS[@]}"; do
        [[ -n "${rows[$target]:-}" ]] || continue
        read -r t row_tag file sha <<< "${rows[$target]}"
        printf '%-25s %s  %-44s %s\n' "$t" "$row_tag" "$file" "$sha"
      done
    } > "$tsv.next"
    mv "$tsv.next" "$tsv"
    ;;
  *)
    sed -n '2,10p' "${BASH_SOURCE[0]}" >&2
    exit 2
    ;;
esac

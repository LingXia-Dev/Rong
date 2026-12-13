#!/usr/bin/env bash
set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m'

WORKSPACE_TOML="Cargo.toml"
NPM_PACKAGE_JSONS=(
  "packages/rong_types/package.json"
  "packages/skill/package.json"
  "packages/test/package.json"
)

CORE_CRATES=(
  "rong_typegen"
  "rong_macro"
  "rong_rt"
  "rong_core"
  "rong"
)

ENGINE_CRATES=(
  "rong_quickjs_sys"
  "rong_intl_tz"
  "rong_intl"
  "rong_quickjs_jit"
  "rong_jscore_sys"
  "rong_jsvm_sys"
  "rong_quickjs"
  "rong_jscore"
  "rong_jsvm"
)

MODULE_CRATES=(
  "rong_console"
  "rong_assert"
  "rong_encoding"
  "rong_url"
  "rong_timer"
  "rong_cron"
  "rong_event"
  "rong_buffer"
  "rong_exception"
  "rong_abort"
  "rong_stream"
  "rong_fs"
  "rong_storage"
  "rong_http"
  "rong_compression"
  "rong_command"
  "rong_redis"
  "rong_sqlite"
  "rong_crypto"
  "rong_worker"
  "rong_s3"
)

BUNDLE_CRATES=(
  "rong_modules"
  "rong_cli"
)

PUBLISHABLE_CRATES=(
  "${CORE_CRATES[@]}"
  "${ENGINE_CRATES[@]}"
  "${MODULE_CRATES[@]}"
  "${BUNDLE_CRATES[@]}"
)

usage() {
  cat << EOF
Usage: $0 <new-version> [OPTIONS]

Bump selected package versions. Rust crates are versioned independently; this
script does not update a global workspace version.

ARGUMENTS:
  <new-version>              New version number, e.g. 0.4.1

SELECTION:
  --crate NAME               Bump one Rust crate; repeatable
  --group NAME               Bump a Rust/npm group; repeatable
                             groups: core, engines, modules, bundles,
                                     non-modules, rust, npm, all
  --npm                      Bump all repo-maintained npm packages
  --npm-package PATH_OR_NAME Bump one npm package by package.json path or name

OPTIONS:
  --commit                   Create a git commit
  -y, --yes                  Skip confirmation prompt
  -h, --help                 Show this help message

EXAMPLES:
  $0 0.4.1 --crate rong_timer
  $0 0.4.1 --crate rong_jscore_sys --crate rong_jscore
  $0 0.4.1 --group modules
  $0 0.4.1 --group npm
  $0 0.4.1 --group all --commit
EOF
  exit 0
}

NEW_VERSION=""
DO_COMMIT=false
AUTO_CONFIRM=false
SELECTED_CRATES=()
SELECTED_NPM_JSONS=()

add_unique() {
  local value=$1
  shift
  local existing
  for existing in "$@"; do
    if [ "$existing" = "$value" ]; then
      return 1
    fi
  done
  return 0
}

add_crate() {
  local crate=$1
  if [ ${#SELECTED_CRATES[@]} -eq 0 ] || add_unique "$crate" "${SELECTED_CRATES[@]}"; then
    SELECTED_CRATES+=("$crate")
  fi
}

add_npm_json() {
  local package_json=$1
  if [ ${#SELECTED_NPM_JSONS[@]} -eq 0 ] || add_unique "$package_json" "${SELECTED_NPM_JSONS[@]}"; then
    SELECTED_NPM_JSONS+=("$package_json")
  fi
}

add_group() {
  local group=$1
  local crate
  case "$group" in
    core)
      for crate in "${CORE_CRATES[@]}"; do add_crate "$crate"; done
      ;;
    engines)
      for crate in "${ENGINE_CRATES[@]}"; do add_crate "$crate"; done
      ;;
    modules)
      for crate in "${MODULE_CRATES[@]}"; do add_crate "$crate"; done
      ;;
    bundles)
      for crate in "${BUNDLE_CRATES[@]}"; do add_crate "$crate"; done
      ;;
    non-modules)
      add_group core
      add_group engines
      add_group bundles
      ;;
    rust)
      add_group core
      add_group engines
      add_group modules
      add_group bundles
      ;;
    npm)
      for package_json in "${NPM_PACKAGE_JSONS[@]}"; do add_npm_json "$package_json"; done
      ;;
    all)
      add_group rust
      add_group npm
      ;;
    *)
      echo -e "${RED}Error: Unknown group: $group${NC}" >&2
      usage
      ;;
  esac
}

while [[ $# -gt 0 ]]; do
  case $1 in
    -h|--help)
      usage
      ;;
    --commit)
      DO_COMMIT=true
      shift
      ;;
    -y|--yes)
      AUTO_CONFIRM=true
      shift
      ;;
    --crate)
      if [[ $# -lt 2 ]]; then
        echo "Error: --crate requires a crate name" >&2
        exit 1
      fi
      add_crate "$2"
      shift 2
      ;;
    --group)
      if [[ $# -lt 2 ]]; then
        echo "Error: --group requires a group name" >&2
        exit 1
      fi
      add_group "$2"
      shift 2
      ;;
    --npm)
      add_group npm
      shift
      ;;
    --npm-package)
      if [[ $# -lt 2 ]]; then
        echo "Error: --npm-package requires a package.json path or package name" >&2
        exit 1
      fi
      add_npm_json "$2"
      shift 2
      ;;
    -*)
      echo "Unknown option: $1" >&2
      usage
      ;;
    *)
      if [ -z "$NEW_VERSION" ]; then
        NEW_VERSION="$1"
      else
        echo "Error: Unexpected argument: $1" >&2
        usage
      fi
      shift
      ;;
  esac
done

if [ "${CI:-}" = "true" ]; then
  AUTO_CONFIRM=true
fi

if [ -z "$NEW_VERSION" ]; then
  echo -e "${RED}Error: New version is required${NC}" >&2
  usage
fi

if ! [[ "$NEW_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[a-zA-Z0-9.]+)?(\+[a-zA-Z0-9.]+)?$ ]]; then
  echo -e "${RED}Error: Invalid version format: $NEW_VERSION${NC}" >&2
  exit 1
fi

if [ ${#SELECTED_CRATES[@]} -eq 0 ] && [ ${#SELECTED_NPM_JSONS[@]} -eq 0 ]; then
  echo -e "${RED}Error: No packages selected.${NC}" >&2
  echo "Select packages with --crate, --group, --npm, or --npm-package." >&2
  exit 1
fi

if [ "$DO_COMMIT" = true ] && ! git diff-index --quiet HEAD -- 2>/dev/null; then
  echo -e "${RED}Error: You have uncommitted changes${NC}" >&2
  exit 1
fi

METADATA_FILE="$(mktemp)"
trap 'rm -f "$METADATA_FILE"' EXIT
cargo metadata --no-deps --format-version 1 > "$METADATA_FILE"

# A pre-1.0 minor bump is semver-breaking. If a selected crate moves outside
# an internal dependent's current Cargo requirement, that dependent must also
# receive the new version; otherwise its already-published manifest keeps
# resolving the old ABI. Expand transitively so bundles are included too.
#
# No version is ever lowered. A requested crate above NEW_VERSION is an error.
# A dependent already at or above NEW_VERSION keeps its version (its
# requirement still follows the workspace table) and is reported: if its
# current version is already published, it needs its own bump.
if [ ${#SELECTED_CRATES[@]} -gt 0 ]; then
  REQUESTED_CRATES=("${SELECTED_CRATES[@]}")
  EXPANDED_CRATES=()
  HELD_CRATES=()
  LOWERED_CRATES=()
  while IFS=' ' read -r kind crate version; do
    case "$kind" in
      select) EXPANDED_CRATES+=("$crate") ;;
      hold) HELD_CRATES+=("$crate $version") ;;
      lower) LOWERED_CRATES+=("$crate $version") ;;
    esac
  done < <(
    node - "$METADATA_FILE" "$NEW_VERSION" \
      "${PUBLISHABLE_CRATES[@]}" --selected-- "${SELECTED_CRATES[@]}" <<'NODE'
const fs = require("fs");
const args = process.argv.slice(2);
const metadataPath = args.shift();
const newVersion = args.shift();
const separator = args.indexOf("--selected--");
if (separator < 0) throw new Error("missing selected-crate separator");

const known = args.slice(0, separator);
const requested = args.slice(separator + 1);
const selected = new Set(requested);
const packages = new Map(
  JSON.parse(fs.readFileSync(metadataPath, "utf8")).packages
    .map((pkg) => [pkg.name, pkg]),
);

function tuple(version) {
  const match = version.match(/^(\d+)\.(\d+)(?:\.(\d+))?([+-].*)?$/);
  if (!match) return null;
  return [Number(match[1]), Number(match[2]), Number(match[3] || 0), match[4] || ""];
}

function compare(left, right) {
  for (let index = 0; index < 3; index += 1) {
    if (left[index] !== right[index]) return left[index] - right[index];
  }
  return 0;
}

function requirementAccepts(requirement, version) {
  const value = tuple(version);
  if (!value || value[3]) return false;

  const req = requirement.trim();
  if (req === "*") return true;
  if (req.startsWith("=")) {
    const exact = tuple(req.slice(1).trim());
    return exact !== null && exact[3] === "" && compare(value, exact) === 0;
  }

  const base = tuple(req.startsWith("^") ? req.slice(1).trim() : req);
  if (!base || base[3]) return false;

  let upper;
  if (base[0] > 0) upper = [base[0] + 1, 0, 0];
  else if (base[1] > 0) upper = [0, base[1] + 1, 0];
  else upper = [0, 0, base[2] + 1];

  return compare(value, base) >= 0 && compare(value, upper) < 0;
}

const target = tuple(newVersion);
if (!target) throw new Error(`invalid version: ${newVersion}`);

function currentVersion(name) {
  const pkg = packages.get(name);
  return pkg ? pkg.version : null;
}

function isAbove(name, ref) {
  const current = tuple(currentVersion(name) || "");
  return current !== null && compare(current, ref) > 0;
}

for (const name of requested) {
  if (isAbove(name, target)) {
    process.stdout.write(`lower ${name} ${currentVersion(name)}\n`);
  }
}

const held = new Set();

let expanded = true;
while (expanded) {
  expanded = false;
  for (const name of known) {
    if (selected.has(name) || held.has(name)) continue;
    const pkg = packages.get(name);
    if (!pkg) continue;

    const needsBump = pkg.dependencies.some((dependency) =>
      dependency.path !== null
      && dependency.kind !== "dev"
      && selected.has(dependency.name)
      && !requirementAccepts(dependency.req, newVersion),
    );
    if (!needsBump) continue;
    const current = tuple(pkg.version);
    if (current !== null && compare(current, target) >= 0) {
      held.add(name);
      process.stdout.write(`hold ${name} ${pkg.version}\n`);
    } else {
      selected.add(name);
      expanded = true;
    }
  }
}

for (const name of known) {
  if (selected.has(name)) process.stdout.write(`select ${name}\n`);
}
for (const name of requested) {
  if (!known.includes(name)) process.stdout.write(`select ${name}\n`);
}
NODE
  )

  if [ ${#LOWERED_CRATES[@]} -gt 0 ]; then
    for entry in "${LOWERED_CRATES[@]}"; do
      echo -e "${RED}Error: refusing to lower ${entry% *} from ${entry#* } to ${NEW_VERSION}${NC}" >&2
    done
    exit 1
  fi

  SELECTED_CRATES=("${EXPANDED_CRATES[@]}")

  if [ ${#HELD_CRATES[@]} -gt 0 ]; then
    for entry in "${HELD_CRATES[@]}"; do
      echo -e "${YELLOW}Keeping reverse dependency ${entry% *} at ${entry#* } (not lowered to ${NEW_VERSION}); if ${entry#* } is already published, give it its own bump.${NC}"
    done
  fi

  for crate in "${SELECTED_CRATES[@]}"; do
    if add_unique "$crate" "${REQUESTED_CRATES[@]}"; then
      echo -e "${YELLOW}Including reverse dependency ${crate} for the ${NEW_VERSION} compatibility boundary.${NC}"
    fi
  done
fi

manifest_for_crate() {
  node - "$METADATA_FILE" "$1" <<'NODE'
const fs = require("fs");
const [metadataPath, crate] = process.argv.slice(2);
const metadata = JSON.parse(fs.readFileSync(metadataPath, "utf8"));
const pkg = metadata.packages.find((item) => item.name === crate);
if (!pkg) process.exit(1);
process.stdout.write(pkg.manifest_path);
NODE
}

crate_version() {
  local manifest=$1
  awk '
    /^\[package\]/ { in_package = 1; next }
    /^\[/ && in_package { exit }
    in_package && /^version[[:space:]]*=/ {
      gsub(/"/, "", $3);
      print $3;
      exit
    }
  ' "$manifest"
}

npm_json_for_selector() {
  local selector=$1
  local package_json

  if [ -f "$selector" ]; then
    printf '%s' "$selector"
    return 0
  fi

  for package_json in "${NPM_PACKAGE_JSONS[@]}"; do
    if [ -f "$package_json" ] && [ "$(node -p "require('./${package_json}').name")" = "$selector" ]; then
      printf '%s' "$package_json"
      return 0
    fi
  done

  return 1
}

RESOLVED_NPM_JSONS=()
if [ ${#SELECTED_NPM_JSONS[@]} -gt 0 ]; then
  for package_json in "${SELECTED_NPM_JSONS[@]}"; do
    if resolved="$(npm_json_for_selector "$package_json")"; then
      if [ ${#RESOLVED_NPM_JSONS[@]} -eq 0 ] || add_unique "$resolved" "${RESOLVED_NPM_JSONS[@]}"; then
        RESOLVED_NPM_JSONS+=("$resolved")
      fi
    else
      echo -e "${RED}Error: Unknown npm package: $package_json${NC}" >&2
      exit 1
    fi
  done
fi

SELECTED_NPM_JSONS=()
if [ ${#RESOLVED_NPM_JSONS[@]} -gt 0 ]; then
  SELECTED_NPM_JSONS=("${RESOLVED_NPM_JSONS[@]}")
fi

if [ ${#SELECTED_NPM_JSONS[@]} -gt 0 ]; then
  for package_json in "${SELECTED_NPM_JSONS[@]}"; do
    if ! node - "$package_json" "$NEW_VERSION" <<'NODE'
const fs = require("fs");
const [file, next] = process.argv.slice(2);
const pkg = JSON.parse(fs.readFileSync(file, "utf8"));
const parse = (v) => (v.match(/^(\d+)\.(\d+)\.(\d+)/) || []).slice(1).map(Number);
const [a, b] = [parse(pkg.version), parse(next)];
for (let i = 0; i < 3; i += 1) {
  if (a[i] !== b[i]) {
    if (a[i] > b[i]) {
      console.error(`Error: refusing to lower ${pkg.name} from ${pkg.version} to ${next}`);
      process.exit(1);
    }
    break;
  }
}
NODE
    then
      exit 1
    fi
  done
fi

echo -e "${BLUE}========================================${NC}"
echo -e "${BLUE}  RongJS Package Version Bump${NC}"
echo -e "${BLUE}========================================${NC}"
echo -e "New version: ${GREEN}${NEW_VERSION}${NC}"
echo ""

if [ ${#SELECTED_CRATES[@]} -gt 0 ]; then
  echo -e "${BLUE}Rust crates:${NC}"
  for crate in "${SELECTED_CRATES[@]}"; do
    manifest="$(manifest_for_crate "$crate" || true)"
    if [ -z "$manifest" ]; then
      echo -e "${RED}Error: Unknown Rust crate: $crate${NC}" >&2
      exit 1
    fi
    echo "  - $crate ($(crate_version "$manifest") -> $NEW_VERSION)"
  done
fi

if [ ${#SELECTED_NPM_JSONS[@]} -gt 0 ]; then
  echo -e "${BLUE}npm packages:${NC}"
  for package_json in "${SELECTED_NPM_JSONS[@]}"; do
    package_name="$(node -p "require('./${package_json}').name")"
    package_version="$(node -p "require('./${package_json}').version")"
    echo "  - $package_name ($package_version -> $NEW_VERSION)"
  done
fi

echo ""
if [ "$AUTO_CONFIRM" != true ]; then
  read -p "Proceed with version bump? (yes/no): " -r
  echo
  if [[ ! $REPLY =~ ^[Yy][Ee][Ss]$ ]]; then
    echo "Aborted."
    exit 0
  fi
fi

FILES_TO_ADD=()

set_manifest_version() {
  local manifest=$1
  NEW_VERSION="$NEW_VERSION" perl -0pi -e '
    my $version = $ENV{NEW_VERSION};
    s/(\[package\][^\[]*?\nversion\s*=\s*")[^"]+(")/$1$version$2/s
      or die "could not update [package].version in $ARGV\n";
  ' "$manifest"
}

set_workspace_dependency_version() {
  local crate=$1
  CRATE="$crate" NEW_VERSION="$NEW_VERSION" perl -0pi -e '
    my $crate = $ENV{CRATE};
    my $version = $ENV{NEW_VERSION};
    s{(\[workspace\.dependencies\]\n)(.*?)(?=\n\[|\z)}{
      my ($heading, $body) = ($1, $2);
      $body =~ s{(^\Q$crate\E\s*=\s*\{[^\n]*)(\})}{
        my ($line, $close) = ($1, $2);
        if ($line =~ /version\s*=\s*"[^"]*"/) {
          $line =~ s/version\s*=\s*"[^"]*"/version = "$version"/;
        } else {
          $line =~ s/\s+$//;
          $line .= qq{, version = "$version"};
        }
        $line . $close;
      }mge;
      $heading . $body;
    }se;
  ' "$WORKSPACE_TOML"
}
if [ ${#SELECTED_CRATES[@]} -gt 0 ]; then
  for crate in "${SELECTED_CRATES[@]}"; do
    manifest="$(manifest_for_crate "$crate")"
    set_manifest_version "$manifest"
    set_workspace_dependency_version "$crate"
    if [ ${#FILES_TO_ADD[@]} -eq 0 ] || add_unique "$manifest" "${FILES_TO_ADD[@]}"; then
      FILES_TO_ADD+=("$manifest")
    fi
    if [ "$manifest" != "$WORKSPACE_TOML" ]; then
      if [ ${#FILES_TO_ADD[@]} -eq 0 ] || add_unique "$WORKSPACE_TOML" "${FILES_TO_ADD[@]}"; then
        FILES_TO_ADD+=("$WORKSPACE_TOML")
      fi
    fi
    echo -e "${GREEN}✓ Updated $crate to $NEW_VERSION${NC}"
  done
fi

if [ ${#SELECTED_NPM_JSONS[@]} -gt 0 ]; then
  for package_json in "${SELECTED_NPM_JSONS[@]}"; do
    node - "$package_json" "$NEW_VERSION" <<'NODE'
const fs = require("fs");
const [file, version] = process.argv.slice(2);
const pkg = JSON.parse(fs.readFileSync(file, "utf8"));
pkg.version = version;
fs.writeFileSync(file, `${JSON.stringify(pkg, null, 2)}\n`);
NODE
    if [ ${#FILES_TO_ADD[@]} -eq 0 ] || add_unique "$package_json" "${FILES_TO_ADD[@]}"; then
      FILES_TO_ADD+=("$package_json")
    fi
    echo -e "${GREEN}✓ Updated $package_json to $NEW_VERSION${NC}"

    package_lock="$(dirname "$package_json")/package-lock.json"
    if [ -f "$package_lock" ]; then
      node - "$package_lock" "$NEW_VERSION" <<'NODE'
const fs = require("fs");
const [file, version] = process.argv.slice(2);
const lock = JSON.parse(fs.readFileSync(file, "utf8"));
lock.version = version;
if (lock.packages?.[""]) lock.packages[""].version = version;
fs.writeFileSync(file, `${JSON.stringify(lock, null, 2)}\n`);
NODE
      if [ ${#FILES_TO_ADD[@]} -eq 0 ] || add_unique "$package_lock" "${FILES_TO_ADD[@]}"; then
        FILES_TO_ADD+=("$package_lock")
      fi
      echo -e "${GREEN}✓ Updated $package_lock to $NEW_VERSION${NC}"
    fi
  done
fi

if [ "$DO_COMMIT" = true ]; then
  git add "${FILES_TO_ADD[@]}"
  git commit -m "chore: bump selected packages to ${NEW_VERSION}"
  echo -e "${GREEN}✓ Created commit${NC}"
fi

echo ""
echo -e "${GREEN}Version bump complete.${NC}"
echo -e "${YELLOW}Next steps:${NC}"
echo -e "  1. Review: ${BLUE}git diff -- ${FILES_TO_ADD[*]}${NC}"
echo -e "  2. Update CHANGELOG.md for the packages being released"
echo -e "  3. Publish with scripts/publish.sh using matching --crate/--group selection"

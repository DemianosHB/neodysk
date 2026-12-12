#!/usr/bin/env bash
# postgres-test-filter.sh <rust-dir> -- prints `packages=<-p …>` and `filter=<nextest filterset>`
# (GITHUB_OUTPUT lines) selecting the tests that can reach PostgreSQL.
#
# A test reaches PostgreSQL only through INFINIDYSK_TEST_POSTGRES_URL; without it those tests
# skip themselves. Every Rust file that names the variable is mapped to the tests it can hold:
#   crates/<c>/tests/<name>.rs        -> the integration binary <package>::<name>
#   crates/<c>/tests/<dir>/…          -> every integration binary of <package> (shared helper)
#   crates/<c>/src/lib.rs | main.rs   -> the whole unit-test binary of <package>
#   crates/<c>/src/<a>/<b>.rs|mod.rs  -> unit tests under the module path <a>::<b>::
# Keep a Postgres test in the same file as (or a module below) the code that reads the variable.

set -euo pipefail

RUST_DIR=${1:?usage: postgres-test-filter.sh <rust-dir>}
cd "$RUST_DIR"

mapfile -t files < <(grep -rl --include='*.rs' 'INFINIDYSK_TEST_POSTGRES_URL' crates | sort)
if [ "${#files[@]}" -eq 0 ]; then
  echo "postgres-test-filter: no file names INFINIDYSK_TEST_POSTGRES_URL" >&2
  exit 1
fi

declare -A packages=()
terms=()
for file in "${files[@]}"; do
  crate=$(printf '%s' "$file" | cut -d/ -f2)
  package=$(sed -n 's/^name *= *"\(.*\)"/\1/p' "crates/$crate/Cargo.toml" | head -n1)
  [ -n "$package" ] || { echo "postgres-test-filter: no package name for $file" >&2; exit 1; }
  packages[$package]=1
  rest=${file#crates/"$crate"/}
  case "$rest" in
    tests/*/*)
      terms+=("(package($package) & kind(test))") ;;
    tests/*.rs)
      name=$(basename "$rest" .rs)
      terms+=("binary_id($package::$name)") ;;
    src/lib.rs | src/main.rs)
      terms+=("binary_id($package)") ;;
    src/*)
      module=${rest#src/}
      module=${module%.rs}
      module=${module%/mod}
      module=${module//\//::}
      terms+=("(binary_id($package) & test(/^${module}::/))") ;;
    *)
      # build.rs, benches, examples: no tests nextest would run.
      ;;
  esac
done

filter=""
for term in "${terms[@]}"; do
  filter+="${filter:+ | }$term"
done
args=""
for package in $(printf '%s\n' "${!packages[@]}" | sort); do
  args+="${args:+ }-p $package"
done

echo "packages=$args"
echo "filter=$filter"

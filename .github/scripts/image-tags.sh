#!/usr/bin/env bash
# image-tags.sh <tag> -- prints the image tags a build of <tag> publishes, one per line: the
# tag itself, plus `latest` when <tag> is the newest stable release.
#
# The existing git tags are read from stdin, one per line. Only stable `vX.Y.Z` tags count:
# a pre-release (`vX.Y.Z-beta.N`), a development build or a rebuild of an older release
# leaves `latest` where it is, so an install on `latest` never gets a beta or a downgrade.

set -euo pipefail

TAG=${1:?usage: image-tags.sh <tag> < existing-tags}
STABLE='^v[0-9]+\.[0-9]+\.[0-9]+$'

# Read the list even when it is not needed: a writer whose pipe closes early dies of SIGPIPE,
# which `pipefail` turns into a failed build.
stable_tags=$(grep -E "$STABLE" || true)

echo "$TAG"
if [[ "$TAG" =~ $STABLE ]]; then
  newest=$(printf '%s\n' "$TAG" "$stable_tags" | sort -V | tail -n1)
  if [ "$newest" = "$TAG" ]; then
    echo latest
  fi
fi

#!/usr/bin/env bash
set -euo pipefail
: "${BASE:?}" "${FEED_REPO:?}" "${PACKAGE_BASE:?}" "${FORGEJO_USERNAME:?}" "${FORGEJO_PACKAGE_TOKEN:?}" "${FORGEJO_FEED_TOKEN:?}" "${MOCHIPREP_DEV_UPDATER_PUBKEY:?}"
if [[ "${BASE%/}" != "${FEED_REPO%.git}/raw/branch/main" ]]; then
  echo "::error::The configured Dev URL does not match the Forgejo manifest repo."
  exit 1
fi

require_tip() {
  local latest_tip
  latest_tip=$(gh api "repos/$GITHUB_REPOSITORY/git/ref/heads/dev" --jq .object.sha)
  if [[ "$latest_tip" != "$GITHUB_SHA" ]]; then
    echo "::notice::Dev feed unchanged. $GITHUB_SHA is no longer the dev tip."
    exit 0
  fi
}

clone_feed() {
  git clone --quiet --branch main --single-branch "$FEED_REPO" "$1"
  if [[ -f "$1/dev/latest.json" ]]; then
    local status=0
    node scripts/dev-update.mjs should-publish "$1/dev/latest.json" publication/latest.json || status=$?
    if [[ "$status" == 3 ]]; then exit 0; fi
    test "$status" = 0
  fi
}

require_tip
node scripts/dev-update.mjs prepare "$VERSION" "$GITHUB_SHA" "$GITHUB_RUN_ATTEMPT" "$PACKAGE_BASE" bundles publication
clone_feed feed-0

# The manifest and the upload use the same package version.
asset_url=$(jq -er '.platforms["windows-x86_64-nsis"].url' publication/latest.json)
asset_base=${asset_url%/*}
[[ "$asset_base" == "${PACKAGE_BASE%/}/"* ]]
for item in publication/*; do
  name=${item##*/}
  [[ "$name" != latest.json ]] || continue
  url="$asset_base/$name"
  status=$(curl --proto '=https' --silent --show-error --output /dev/null --write-out '%{http_code}' \
    --user "$FORGEJO_USERNAME:$FORGEJO_PACKAGE_TOKEN" --upload-file "$item" "$url")
  case "$status" in
    201|409) ;;
    *) echo "::error::Forgejo rejected $name (HTTP $status)."; exit 1 ;;
  esac
  # This also checks immutable-file conflicts and proves the updater can read the same bytes.
  curl --proto '=https' --proto-redir '=https' --location --fail --silent --show-error --output existing "$url"
  cmp "$item" existing
done

# A normal push fails if another job advanced the manifest branch after cloning it.
authorization=$(printf '%s:%s' "$FORGEJO_USERNAME" "$FORGEJO_FEED_TOKEN" | base64 -w0)
echo "::add-mask::$authorization"
for retry in 1 2 3; do
  checkout=feed-$retry
  clone_feed "$checkout"
  mkdir -p "$checkout/dev"
  cp publication/latest.json "$checkout/dev/latest.json"
  git -C "$checkout" add -- dev/latest.json
  git -C "$checkout" -c user.name='MochiPrep Dev CI' -c user.email='actions@users.noreply.github.com' \
    commit --quiet -m "Publish Dev $VERSION ($GITHUB_SHA)"
  require_tip
  if GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0="http.$FEED_REPO.extraHeader" \
      GIT_CONFIG_VALUE_0="Authorization: Basic $authorization" \
      git -C "$checkout" push --quiet origin HEAD:refs/heads/main; then
    exit 0
  fi
  echo "::warning::Forgejo manifest push attempt $retry failed. Rechecking publish state."
done
echo "::error::Could not advance the Dev manifest after three attempts."
exit 1

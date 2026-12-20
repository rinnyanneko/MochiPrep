#!/usr/bin/env bash
set -euo pipefail
: "${BASE:?}" "${PACKAGE_BASE:?}" "${FORGEJO_USERNAME:?}" "${FORGEJO_PACKAGE_TOKEN:?}" "${CHANNEL:?}" "${GH_TOKEN:?}"
case "$CHANNEL" in stable|dev) ;; *) exit 1 ;; esac

feed_branch=update-feed
feed_repo="https://github.com/$GITHUB_REPOSITORY.git"
# The API raw path, not /raw/branch/: the web paths sit behind a bot check that answers
# non-browser clients with an HTML challenge page, and the API paths do not.
forgejo_base="https://code.mirukuneko.cc/api/v1/repos/mirukuneko/MochiPrep/raw/$feed_branch"
if [[ "${BASE%/}" != "$forgejo_base" ]]; then
  echo "::error::The updater base must be the mirrored Forgejo update-feed branch."
  exit 1
fi
manifest_path="$CHANNEL/latest.json"
# The Dev channel's plugins advance with its app: a feed without them would leave Dev
# builds with the plugins of another version. Stable's are assets of the GitHub release.
plugins=plugin-publication
catalogs=(plugins.json plugins.json.minisig integrations.json integrations.json.minisig)
if [[ "$CHANNEL" == dev ]]; then
  for name in "${catalogs[@]}"; do
    if [[ ! -f "$plugins/$name" ]]; then
      echo "::error::The Dev plugin catalog $name is missing."
      exit 1
    fi
  done
fi

require_current() {
  local latest
  if [[ "$CHANNEL" == dev ]]; then
    latest=$(gh api "repos/$GITHUB_REPOSITORY/git/ref/heads/dev" --jq .object.sha)
    [[ "$latest" == "$GITHUB_SHA" ]] && return 0
  else
    latest=$(gh api "repos/$GITHUB_REPOSITORY/releases/latest" --jq .tag_name)
    [[ "$latest" == "$STABLE_TAG" ]] && return 0
  fi
  echo "::notice::The $CHANNEL feed is unchanged because the build is no longer current."
  exit 0
}

checkout_feed() {
  local target=$1 remote_branch status
  git init --quiet "$target"
  git -C "$target" remote add origin "$feed_repo"
  remote_branch=$(git -C "$target" ls-remote --heads origin "refs/heads/$feed_branch")
  if [[ -n "$remote_branch" ]]; then
    git -C "$target" fetch --quiet --depth=1 origin "refs/heads/$feed_branch"
    git -C "$target" checkout --quiet --detach FETCH_HEAD
  fi
  if [[ -f "$target/$manifest_path" ]]; then
    status=0
    node scripts/dev-update.mjs should-publish "$target/$manifest_path" publication/latest.json "$CHANNEL" || status=$?
    if [[ "$status" == 3 ]]; then exit 0; fi
    test "$status" = 0
  fi
}

require_current
checkout_feed feed-preflight

asset_url=$(jq -er '.platforms["windows-x86_64-nsis"].url' publication/latest.json)
asset_base=${asset_url%/*}
[[ "$asset_base" == "${PACKAGE_BASE%/}/"* ]]

# Files already there are from an earlier attempt, and must be the same bytes.
upload() {
  local item=$1 url=$2 name=${1##*/} status
  status=$(curl --proto '=https' --silent --show-error --output /dev/null --write-out '%{http_code}' \
    --user "$FORGEJO_USERNAME:$FORGEJO_PACKAGE_TOKEN" --upload-file "$item" "$url")
  case "$status" in
    201|409) ;;
    *) echo "::error::Forgejo rejected $name (HTTP $status)."; exit 1 ;;
  esac
  curl --proto '=https' --proto-redir '=https' --location --fail --silent --show-error --output existing "$url"
  cmp "$item" existing
}

for item in publication/*; do
  name=${item##*/}
  [[ "$name" != latest.json ]] || continue
  upload "$item" "$asset_base/$name"
done
if [[ "$CHANNEL" == dev ]]; then
  # Where the signed catalogs say they are, which may be an earlier attempt's folder.
  jq -er '.plugins[].targets[].url' "$plugins/plugins.json" "$plugins/integrations.json" > plugin-urls
  while IFS= read -r url; do
    [[ "$url" == "${PACKAGE_BASE%/}/"* ]]
    upload "$plugins/${url##*/}" "$url"
  done < plugin-urls
fi

# A normal Git push serializes channel updates without discarding the other channel's manifest.
authorization=$(printf 'x-access-token:%s' "$GH_TOKEN" | base64 | tr -d '\n')
echo "::add-mask::$authorization"
for retry in 1 2 3; do
  checkout=feed-$retry
  checkout_feed "$checkout"
  mkdir -p "$checkout/$CHANNEL"
  cp publication/latest.json "$checkout/$manifest_path"
  git -C "$checkout" add -- "$manifest_path"
  # In the same commit, so the app and the plugins it finds are always of one build.
  if [[ "$CHANNEL" == dev ]]; then
    cp "${catalogs[@]/#/$plugins/}" "$checkout/$CHANNEL/"
    git -C "$checkout" add -- "${catalogs[@]/#/$CHANNEL/}"
  fi
  git -C "$checkout" -c user.name='MochiPrep update CI' -c user.email='actions@users.noreply.github.com' \
    commit --quiet -m "Advance the MochiPrep $CHANNEL update feed"
  require_current
  if GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0="http.$feed_repo.extraHeader" \
      GIT_CONFIG_VALUE_0="Authorization: Basic $authorization" \
      git -C "$checkout" push --quiet origin "HEAD:refs/heads/$feed_branch"; then
    exit 0
  fi
  echo "::warning::Update manifest push attempt $retry failed. Rechecking publish state."
done
echo "::error::Could not advance the update manifest after three attempts."
exit 1

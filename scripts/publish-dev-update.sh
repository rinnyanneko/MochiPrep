#!/usr/bin/env bash
set -euo pipefail
: "${BASE:?}" "${BUCKET:?}" "${AWS_ENDPOINT_URL:?}" "${MOCHIPREP_DEV_UPDATER_PUBKEY:?}"
tip() { gh api "repos/$GITHUB_REPOSITORY/git/ref/heads/dev" --jq .object.sha; }
require_tip() {
  local latest_tip
  latest_tip=$(tip)
  if [[ "$latest_tip" != "$GITHUB_SHA" ]]; then
    echo "::warning::Dev feed unchanged. ${GITHUB_SHA} is no longer the dev tip."
    exit 0
  fi
}
require_tip
node scripts/dev-update.mjs prepare "$VERSION" "$GITHUB_SHA" "$GITHUB_RUN_ATTEMPT" "$BASE" bundles publication
publication_condition() {
  local old etag status
  old=$(aws s3api list-objects-v2 --bucket "$BUCKET" --prefix dev/latest.json --query 'Contents[?Key==`dev/latest.json`].Key | [0]' --output text)
  condition=(--if-none-match '*')
  if [[ "$old" != None ]]; then
    etag=$(aws s3api get-object --bucket "$BUCKET" --key dev/latest.json prior.json --query ETag --output text)
    condition=(--if-match "$etag")
    status=0
    node scripts/dev-update.mjs should-publish prior.json publication/latest.json || status=$?
    if [[ "$status" == 3 ]]; then exit 0; fi
    test "$status" = 0
  fi
}
publication_condition
# Bundles signed again on a rerun can have different bytes with the same app version.
prefix="dev/builds/$GITHUB_SHA/$VERSION/$GITHUB_RUN_ATTEMPT"
for item in publication/*; do
  name=${item##*/}
  [[ "$name" != latest.json ]] || continue
  key="$prefix/$name"
  if ! aws s3api put-object --bucket "$BUCKET" --key "$key" --body "$item" --if-none-match '*' --cache-control 'public,max-age=31536000,immutable' >/dev/null; then
    aws s3api get-object --bucket "$BUCKET" --key "$key" existing >/dev/null
    cmp "$item" existing
  fi
  curl --proto '=https' --fail --silent --show-error --retry 2 --head "${BASE%/}/$key" >/dev/null
done
for retry in 1 2 3; do
  publication_condition
  require_tip
  if aws s3api put-object --bucket "$BUCKET" --key dev/latest.json --body publication/latest.json --content-type application/json --cache-control 'no-cache' "${condition[@]}" >/dev/null; then
    exit 0
  fi
  echo "::warning::Dev manifest write attempt $retry failed. Rechecking publish state."
done
echo "::error::Could not advance the Dev manifest after three attempts."
exit 1

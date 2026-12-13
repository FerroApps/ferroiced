#!/usr/bin/env bash
# Brings new commits of upstream iced (iced-rs/iced, branch $UPSTREAM_BRANCH) into ferroiced
# without touching our own commits: upstream is MERGED (never rebased) into a fresh
# `fix/upstream-sync-<sha>` branch off $BASE, which is pushed and proposed as a pull request.
# Nothing is ever force-pushed and $BASE is never pushed to.
#
#   - Upstream already in $BASE                    -> nothing to do.
#   - An open sync PR already holds upstream's tip  -> nothing to do.
#   - An open sync PR exists, upstream moved on     -> upstream is merged into that PR's branch
#     (plain push); on conflicts the PR gets a comment instead.
#   - Otherwise a new branch: clean merge -> the merge commit is pushed; conflicts -> upstream's
#     tip itself is pushed, so the PR shows the conflicts for GitHub's (or a local) resolver.
#
# Needs: GH_TOKEN, REPO (owner/name), BASE, UPSTREAM_REPO, UPSTREAM_BRANCH; run from a full
# checkout of $BASE whose `origin` can push.
set -euo pipefail

: "${GH_TOKEN:?}" "${REPO:?}" "${BASE:?}" "${UPSTREAM_REPO:?}" "${UPSTREAM_BRANCH:?}"
prefix=fix/upstream-sync-

git remote add upstream "https://github.com/$UPSTREAM_REPO" 2>/dev/null || true
git fetch --no-tags upstream "+refs/heads/$UPSTREAM_BRANCH:refs/remotes/upstream/$UPSTREAM_BRANCH"
git fetch --no-tags origin "+refs/heads/$BASE:refs/remotes/origin/$BASE"
tip=$(git rev-parse "refs/remotes/upstream/$UPSTREAM_BRANCH^{commit}")
short=${tip:0:9}
compare="https://github.com/$UPSTREAM_REPO/compare/$(git merge-base "origin/$BASE" "$tip")...$tip"

if git merge-base --is-ancestor "$tip" "origin/$BASE"; then
  echo "$BASE already contains $UPSTREAM_REPO@$UPSTREAM_BRANCH ($short)"
  exit 0
fi

open=$(gh api "repos/$REPO/pulls?state=open&base=$BASE&per_page=100" \
  --jq "[.[] | select(.head.repo.full_name == \"$REPO\" and (.head.ref | startswith(\"$prefix\")))][0] | select(. != null) | \"\(.number) \(.head.ref)\"")

if [ -n "$open" ]; then
  read -r number branch <<< "$open"
  git fetch --no-tags origin "+refs/heads/$branch:refs/remotes/origin/$branch"
  if git merge-base --is-ancestor "$tip" "origin/$branch"; then
    echo "Open PR #$number already holds $short"
    exit 0
  fi
  git checkout -B "$branch" "origin/$branch"
  if git merge --no-ff --no-edit -m "Merge $UPSTREAM_REPO $UPSTREAM_BRANCH ($short)" "$tip"; then
    git push origin "$branch"
    gh api "repos/$REPO/issues/$number/comments" \
      -f body="Upstream \`$UPSTREAM_BRANCH\` moved on: merged $UPSTREAM_REPO@$short into this branch." >/dev/null
    echo "Updated PR #$number with $short"
  else
    git merge --abort
    gh api "repos/$REPO/issues/$number/comments" \
      -f body="Upstream \`$UPSTREAM_BRANCH\` moved on to $UPSTREAM_REPO@$short, but merging it into this branch conflicts. Merge it by hand (\`git merge $tip\`), or merge this PR first and the next sync run opens a new one." >/dev/null
    echo "::warning::PR #$number: merging $short conflicts; commented on the PR"
  fi
  exit 0
fi

branch="$prefix$short"
git checkout -B "$branch" "origin/$BASE"
if git merge --no-ff --no-edit -m "Merge $UPSTREAM_REPO $UPSTREAM_BRANCH ($short)" "$tip"; then
  conflicts=false
  title="Merge upstream iced $UPSTREAM_BRANCH ($short)"
else
  git merge --abort
  conflicts=true
  git checkout -B "$branch" "$tip"
  title="Merge upstream iced $UPSTREAM_BRANCH ($short): conflicts"
fi
git push origin "$branch"

if $conflicts; then
  note="**Conflicts.** Merging this into \`$BASE\` conflicts with our own changes, so the branch is
upstream's tip as is. Resolve it with GitHub's *Resolve conflicts* button, or locally:
\`git checkout $branch && git merge origin/$BASE\`, fix, commit, push. Keep our side wherever a
fork change (README \"What the fork changes\") is involved."
else
  note="Merges cleanly; CI on the branch tests the merged result."
fi
body=$(cat <<BODY
Brings $UPSTREAM_REPO \`$UPSTREAM_BRANCH\` up to $UPSTREAM_REPO@$tip into \`$BASE\`.

Upstream changes: $compare

$note

Merge with **Create a merge commit** (never squash or rebase), so upstream history stays shared
and the next sync only brings what is new.

Opened by the \`Upstream sync\` workflow (\`.github/workflows/upstream-sync.yml\`).
BODY
)
gh api "repos/$REPO/pulls" -f title="$title" -f head="$branch" -f base="$BASE" -f body="$body" --jq '.html_url'

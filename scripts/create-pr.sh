#!/usr/bin/env bash
# Verified PR flow: local gate must pass before push or `gh pr create` (ADR-041).
# Usage: scripts/create-pr.sh [--title "type(scope): subject"] [--body "..." | --fill] [--draft]
set -euo pipefail
cd "$(dirname "$0")/.."

branch="$(git branch --show-current)"
if [[ -z "$branch" || "$branch" == "main" ]]; then
  echo "FAIL: create a feature branch before opening a PR (current: ${branch:-detached})" >&2
  exit 1
fi
if [[ -n "$(git status --porcelain)" ]]; then
  echo "FAIL: working tree is dirty; commit or stash before verifying and creating a PR" >&2
  exit 1
fi

echo "== local gate (must pass before push/PR)"
bash scripts/verify.sh

echo "== push $branch"
git push -u origin "$branch"

echo "== open PR"
gh pr create "$@"

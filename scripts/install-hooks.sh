#!/usr/bin/env bash
# Enable the local pre-push verification gate (ADR-041).
set -euo pipefail
cd "$(dirname "$0")/.."
git config core.hooksPath .githooks
chmod +x .githooks/pre-push
echo "OK: git hooksPath=.githooks; pre-push runs scripts/verify.sh"

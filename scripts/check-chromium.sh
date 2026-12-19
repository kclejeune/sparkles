#!/usr/bin/env bash
# Run in ui with the same Playwright and environment as the tests.
set -euo pipefail
browser=$(pnpm exec node -p 'require("@playwright/test").chromium.executablePath()')
if [[ ! -f $browser || ! -x $browser ]]; then
  if [[ -e /etc/NIXOS ]]; then
    echo "No executable Chromium at $browser. Unset stale PLAYWRIGHT_BROWSERS_PATH and run 'nix develop -c mise run ui:e2e'." >&2
    exit 1
  fi
  pnpm exec playwright install chromium
fi
[[ -f $browser && -x $browser ]] || {
  echo "Playwright did not install an executable Chromium at $browser" >&2
  exit 1
}
echo "Chromium: $browser"

#!/usr/bin/env sh
# Run oxfmt with ui/.oxfmtrc.json, falling back to the primary worktree's
# ui/node_modules/.bin/oxfmt so git hooks work in linked worktrees without
# their own ui/node_modules install.
set -eu

oxfmt="./ui/node_modules/.bin/oxfmt"
if [ ! -x "$oxfmt" ]; then
  common_dir=$(git rev-parse --git-common-dir 2> /dev/null || true)
  if [ -n "$common_dir" ] && [ -d "$common_dir/.." ]; then
    primary_root=$(cd "$common_dir/.." && pwd)
    oxfmt="$primary_root/ui/node_modules/.bin/oxfmt"
  fi
fi

if [ ! -x "$oxfmt" ]; then
  printf '%s\n' "oxfmt not found in ui/node_modules/.bin. Run 'mise run ui:install'." >&2
  exit 1
fi

exec "$oxfmt" --config ui/.oxfmtrc.json --no-error-on-unmatched-pattern "$@"

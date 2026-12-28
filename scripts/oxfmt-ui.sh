#!/usr/bin/env sh
# Run oxfmt with ui/.oxfmtrc.json, falling back to another non-bare worktree's
# ui/node_modules/.bin/oxfmt so git hooks work in linked worktrees without
# their own ui/node_modules install.
set -eu

oxfmt="./ui/node_modules/.bin/oxfmt"
if [ ! -x "$oxfmt" ]; then
  oxfmt=""
  worktrees=$(git worktree list --porcelain 2> /dev/null || true)
  if [ -n "$worktrees" ]; then
    oxfmt=$(
      printf '%s\n\n' "$worktrees" | while IFS= read -r line; do
        case "$line" in
          "worktree "*)
            wt=${line#worktree }
            is_bare=0
            ;;
          bare)
            is_bare=1
            ;;
          "")
            if [ "${is_bare:-0}" -eq 0 ] && [ -n "${wt:-}" ] && [ -f "$wt/ui/package.json" ] && [ -x "$wt/ui/node_modules/.bin/oxfmt" ]; then
              printf '%s\n' "$wt/ui/node_modules/.bin/oxfmt"
              break
            fi
            wt=""
            is_bare=0
            ;;
        esac
      done
    )
  fi
fi

if [ -z "$oxfmt" ] || [ ! -x "$oxfmt" ]; then
  printf '%s\n' "oxfmt not found in ui/node_modules/.bin. Run 'mise run ui:install'." >&2
  exit 1
fi

exec "$oxfmt" --config ui/.oxfmtrc.json --no-error-on-unmatched-pattern "$@"

# AGENTS.md: Repo hygiene

Scope: branching, remotes and safety. The design is in [README.md](README.md).

## Branches

Single trunk: `main`. Use short-lived `feature/x` or `fix/x` branches, open a
pull request on GitHub, and delete the branch once merged.

## Remotes

- `origin`: GitHub (`Breadway/knead`). The primary: push and open PRs here.
- `forgejo`: `git.breadway.dev/Breadway/knead`. The secondary copy. Do not
  merge PRs there: work merged only on a mirror can be overwritten.

Issues are tracked on breadboard under the key `KNEAD`.

Every PR description needs a closing line with the GitHub issue number, such as
`Closes #3 (KNEAD-3)`. Breadboard uses it to show the PR and issue as one; a
plain mention or a comment with the URL does not link them.

## Safety

- Test Knead nested in a window or in a private headless session. Never take
  over a live session or its display without being asked.
- Never run nested tests against the live `XDG_RUNTIME_DIR`, and keep XWayland
  off unless its display number is isolated from the live one.

## Don't

- Don't embed credentials in remote URLs.

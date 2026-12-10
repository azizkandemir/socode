# Project-Scoped GitHub Authentication

SOCode lets each project choose a specific GitHub account from the accounts
signed in to the GitHub CLI (`gh`), so personal, work, and open-source
repositories can be used side by side without switching the globally active
`gh` account.

## Managing Accounts

SOCode delegates credential storage and OAuth authentication to the GitHub CLI
(`gh`). SOCode does not store GitHub tokens anywhere in workspace settings,
project files, logs, or error messages.

Open a project's menu and choose **GitHub account…** to:

- View every GitHub account known to `gh` across `github.com` and GitHub
  Enterprise hosts, along with its authentication status.
- Choose **Default (GitHub CLI)** (existing behavior) or pick a specific
  account for the project.
- Click **Add account** to run `gh auth login` in an interactive terminal tab.
- Click **Reauthenticate** on an expired, revoked, or missing account to run
  `gh auth login --hostname <host>` in a terminal tab.
- Disconnect an individual account (`gh auth logout --hostname <host> --user <login>`)
  after confirmation without affecting other accounts.
- Click **Reset to default** to clear the project override.

Only a non-secret account reference (`host`, optional numeric GitHub `userId`,
and `login`) is saved in the local workspace settings on this machine. Nothing
is written to `.socode/`, so personal account selections are never committed to
shared repository files.

## Account Resolution and Isolation

When a project has an explicit GitHub account configured:

1. SOCode resolves the token on demand via
   `gh auth token --hostname <host> --user <login>`.
2. The token is placed only in that single child subprocess's environment
   (`GH_TOKEN` for `github.com`, or `GH_ENTERPRISE_TOKEN` and `GH_HOST` for
   GitHub Enterprise hosts).
3. SOCode never calls `gh auth switch` and never mutates its own process
   environment, so two projects with different accounts can run Git and GitHub
   operations concurrently without interfering with each other.
4. If the chosen account is missing, disconnected, expired, or revoked, SOCode
   returns an actionable error and never silently falls back to another account.
5. Projects without an explicit choice keep the existing default behavior,
   including reading directory-scoped `GH_CONFIG_DIR` / `GH_TOKEN` variables
   from the login shell on macOS and Linux.

## Operations Covered

Project-scoped authentication applies to SOCode's own project operations:

- Git remote operations (`git fetch`, `git pull`, `git push`, `git clone`)
  against HTTPS remotes on the chosen account's host.
- Pull request creation, status, branch checks, candidates, metadata, and
  conflict-resolution fetches.
- Project Inbox GitHub queries and actions.
- Mono pull request summary cards.
- Worktree base fetches and remote operations.

Account-wide surfaces that are not tied to a single project (global GitHub
activity notifications, onboarding status discovery, and cross-repo merged-PR
contribution lookups) continue to use the default GitHub CLI account.

## Worktrees

Linked worktrees — including external worktrees outside the main repository
directory — automatically resolve back to their main repository checkout and
inherit the project's chosen GitHub account. There are no per-worktree account
settings and no duplicated credentials.

## Separation from Git Commit Identity

Selecting a GitHub account never modifies `user.name` or `user.email`, never
sets `GIT_AUTHOR_*` or `GIT_COMMITTER_*`, never infers commit identity from
the GitHub account, and never alters commit signing configuration.

## Limitations

- **SSH remotes**: SSH keys and `~/.ssh/config` decide Git fetch, pull, and
  push identity for `git@...` and `ssh://...` remotes. Selecting a GitHub
  account does not alter SSH identity or rewrite remote URLs; it still applies
  to GitHub CLI and API operations (such as pull requests and Inbox).
- **Non-`gh` HTTPS credential helpers**: For HTTPS remotes matching a project's
  chosen GitHub account, SOCode passes host-scoped
  `-c credential.https://<host>.helper=` and
  `-c credential.https://<host>.helper=!gh auth git-credential` flags to that
  single Git command so the chosen account is used without modifying your Git
  configuration or affecting non-GitHub remotes.
- **Terminals and agents**: SOCode does not inject GitHub tokens into
  interactive terminals or agent subprocesses. Terminals and agents keep the
  shell's own GitHub CLI environment.
- **Windows**: Explicit per-project GitHub account selection works through
  `gh auth token`, while the fallback login-shell `GH_CONFIG_DIR` discovery for
  default-mode projects remains a Unix-only mechanism.

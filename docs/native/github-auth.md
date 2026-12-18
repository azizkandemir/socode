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
  account for the project, review its commit name and editable email, and
  click **Save**.
- Click **Add account** to run `gh auth login` in an interactive terminal tab.
- Click **Reauthenticate** on an expired, revoked, or missing account to run
  `gh auth login --hostname <host>` in a terminal tab.
- Disconnect an individual account (`gh auth logout --hostname <host> --user <login>`)
  after confirmation without affecting other accounts.
- Click **Reset to default** (and **Save**) to clear the project override.

Only a non-secret account reference (`host`, optional numeric GitHub `userId`,
`login`, and the remembered repository-local `commitIdentity`) is saved in the
local workspace settings on this machine. Nothing is written to `.socode/`, so
personal account selections are never committed to shared repository files.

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

## Git Commit Identity

Saving a GitHub account for a project also sets that repository's local
`user.name` and `user.email` through `git config --local` in the main checkout:

- **How identity is resolved**: SOCode reads the account's profile via
  `gh api --hostname <host> user` with the account's own token (without
  requiring or requesting the `user:email` scope). The commit name uses the
  profile `name` (falling back to `login`), and the email uses the public
  profile `email` or falls back to `<id>+<login>@users.noreply.github.com` on
  `github.com` (and `<id>+<login>@users.noreply.<host>` on GitHub Enterprise
  hosts, which the dialog flags as derived so you can verify or edit it).
- **Review before saving**: The dialog displays the commit name and an editable
  email field before anything is written. Choosing an account or **Default
  (GitHub CLI)** stays pending until you click **Save**.
- **Shared across tools and worktrees**: Because the identity is stored via
  `git config --local` in the main repository checkout (never `--global` and
  never `extensions.worktreeConfig`), commits from SOCode, terminals, agent
  subprocesses, external Git clients, and linked worktrees all carry the same
  identity. Worktree branch prefixes configured to use the Git username also
  follow the repository-local `user.name`.
- **Existing identities (local or global)**: SOCode compares the account's
  identity against the identity currently in effect for the repository's main
  checkout — repository-local `user.name` / `user.email` when set, otherwise
  what `git config --get` resolves from global, system, and `includeIf`
  configuration. If a different identity is already in effect, SOCode never
  replaces it silently: the dialog shows both identities and defaults to
  keeping the current one. Keeping a global identity writes nothing to
  repository-local configuration, so later changes to global Git configuration
  still apply; choosing **Use account identity** writes repository-local
  `user.name` and `user.email`. When no identity is in effect anywhere or the
  identity in effect already matches the account's, no choice is shown and the
  repository-local identity is written.
- **Clearing or changing the account**: SOCode remembers the name and email it
  wrote next to the saved account in local workspace settings. Clearing to
  **Default (GitHub CLI)** removes the two repository-local values, and
  switching accounts replaces them, only when the repository still holds what
  the previous account wrote. If you edited the repository-local identity by
  hand in the meantime, SOCode leaves it alone and says so in the dialog.
- **What stays unchanged**: Checkpoint commits keep
  `SOCode <checkpoint@socode.local>`. Global and system Git configuration,
  commit signing settings, remote URLs, and SSH configuration are never
  modified. Projects without a selected account (and accounts saved before this
  change until saved again in the dialog) have nothing written.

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
  shell's own GitHub CLI environment, while commits made there automatically
  use the repository-local `user.name` and `user.email` written when the
  account was saved.
- **Windows**: Explicit per-project GitHub account selection works through
  `gh auth token`, while the fallback login-shell `GH_CONFIG_DIR` discovery for
  default-mode projects remains a Unix-only mechanism.

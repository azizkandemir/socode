# Security

## Reporting a vulnerability

Please **do not** open a public issue, discussion or pull request for a
security problem.

Report it privately through GitHub:
[**Report a vulnerability**](https://github.com/socodehq/socode/security/advisories/new)
(the Security tab of this repository). If you cannot use GitHub, email
team@socode.dev with "Security" in the subject.

Include:

- the SOCode version and your macOS version,
- what an attacker can do and what they need for it (a malicious web page, a
  crafted repository, a local account, ...),
- steps or a proof of concept that reproduce it.

We aim to acknowledge a report within three working days and to keep you
posted until it is fixed. Once a fix ships, we publish an advisory and credit
you, unless you prefer to stay anonymous. Please give us a reasonable time to
ship the fix before you disclose the problem publicly.

## Supported versions

Only the latest release gets security fixes. The app updates itself; fixes for
serious problems are published as critical updates that cannot be postponed.

## Scope

In scope, for example:

- the app itself: its browser (Chromium sandboxing, permissions, saved
  passwords and their keychain storage), plugins and their permissions, the
  local tools it offers agents (browser, database, code and run tools),
  Remote Control, and the handling of untrusted repository content;
- the update path: the feed at `updates.socode.dev`, update signatures and
  installation;
- the web side in [socodehq/socode.dev](https://github.com/socodehq/socode.dev).

Not in scope:

- What an agent does once you let it run. SOCode starts the agent CLIs you
  have installed (Claude Code, Codex, Cursor and others); a session can read
  and change files and run commands just as those tools can in a terminal.
  Problems in those CLIs belong to their makers.
- Chromium vulnerabilities that are fixed upstream but not yet in a SOCode
  release: please still tell us so we can ship the update sooner.
- Gatekeeper warnings on first launch. Releases are signed with SOCode's own
  certificate but not notarized by Apple yet; this is expected (see the
  [README](README.md#install)).

## Verifying a download

Every release on [GitHub Releases](https://github.com/socodehq/socode/releases)
lists the SHA-256 checksum of its disk image. Updates the app installs itself
are verified with the updater's EdDSA signature before they are installed.

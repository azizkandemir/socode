# Privacy: anonymous usage counts

SOCode counts how many people use it, and nothing more. This
page lists everything it sends for that, and how to turn it off.

## What is sent

Four values:

| Value | Example | What it is |
|---|---|---|
| `id` | `3b241101-e2bb-4255-8caf-4136c566a962` | A random install ID (UUID v4), made once on your Mac and kept in SOCode's data folder (`install-id`). It is not derived from your hardware, your name, your account or anything else, so it cannot be traced back to you. |
| `v` | `0.2.0` | The SOCode version. |
| `os` | `26.1` | The macOS version. |
| `arch` | `arm64` | The processor type (`arm64` or `x86_64`). |

They are sent in two ways, both to `updates.socode.dev`:

- **The update check** appends them to the update feed's address
  (`/appcast.xml?id=…&v=…&os=…&arch=…`). This counts installs and daily
  active users.
- **A heartbeat** posts them as JSON to `/v1/heartbeat` shortly after launch
  and then every ten minutes while SOCode runs. This counts how many are
  online now.

Nothing else is ever sent: no name, email, account, project, file, folder,
URL, setting or anything you type. The server stores no IP addresses.

Development builds and runs on any data folder other than the installed
app's send nothing.

## Turning it off

Settings > General > Privacy > "Share anonymous usage counts". Off, the
heartbeat stops and the update check goes out without these values (updates
keep working). No install ID is created while it is off.

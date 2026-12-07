//! Anonymous usage counts (docs/native/privacy.md): a random
//! install id, the update feed's query parameters and a light heartbeat.
//!
//! What is sent, and only this: the install id (a random UUID v4 created once
//! in the data folder, never derived from the hardware, the user or an
//! account), the app version, the macOS version and the CPU architecture.
//! Never a project, a file, a URL or anything the user typed.
//!
//! The user turns it off with "Share anonymous usage counts" in Settings >
//! General > Privacy; the app keeps that choice in the workspace preferences
//! and mirrors it into the data folder (`usage-counts-off`), so code without
//! the UI (the updater, [`feed_parameters`]) reads it from the folder alone.
//!
//! Only the installed app counts: debug builds and runs on any other data
//! folder (`MONOCODE_NATIVE_DATA_DIR`, `--dev-data`, a custom database) send
//! nothing, so development never shows up in the numbers.
//! `MONOCODE_USAGE_COUNTS=1` counts such a run anyway (to test against a
//! local server, with `MONOCODE_USAGE_URL`); `MONOCODE_USAGE_COUNTS=0` turns
//! counting off for any run.
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

/// Where the heartbeat goes (the Worker at `updates.socode.dev`).
pub const HEARTBEAT_URL: &str = "https://updates.socode.dev/v1/heartbeat";
/// How often a running app says it is online.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// The first heartbeat, shortly after launch.
const FIRST_HEARTBEAT: Duration = Duration::from_secs(30);
/// A heartbeat that takes longer is dropped; the next one comes on time.
const TIMEOUT: Duration = Duration::from_secs(10);

/// The install id's file in the data folder.
const INSTALL_ID_FILE: &str = "install-id";
/// Present while the user has turned usage counts off.
const OPT_OUT_FILE: &str = "usage-counts-off";

/// What one count carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counts {
    pub id: String,
    pub version: String,
    pub os: String,
    pub arch: String,
}

impl Counts {
    /// The update feed's query parameters, in the contract's order.
    pub fn parameters(&self) -> Vec<(String, String)> {
        vec![
            ("id".into(), self.id.clone()),
            ("v".into(), self.version.clone()),
            ("os".into(), self.os.clone()),
            ("arch".into(), self.arch.clone()),
        ]
    }
    /// The heartbeat's JSON body: `{"id","v","os","arch"}`.
    pub fn heartbeat_body(&self) -> String {
        serde_json::json!({
            "id": self.id,
            "v": self.version,
            "os": self.os,
            "arch": self.arch,
        })
        .to_string()
    }
}

/// The query parameters the update feed request appends (`id`, `v`, `os`,
/// `arch`), or none when the user opted out or this run is not counted.
pub fn feed_parameters(data_dir: &Path) -> Vec<(String, String)> {
    if !counted(data_dir) {
        return Vec::new();
    }
    counts(data_dir)
        .map(|counts| counts.parameters())
        .unwrap_or_default()
}

/// Whether the user shares usage counts (on unless turned off).
pub fn sharing(data_dir: &Path) -> bool {
    !data_dir.join(OPT_OUT_FILE).exists()
}

/// Keeps the user's choice in the data folder. Writes only on a change.
pub fn set_sharing(data_dir: &Path, on: bool) -> std::io::Result<()> {
    let marker = data_dir.join(OPT_OUT_FILE);
    match (on, marker.exists()) {
        (true, true) => std::fs::remove_file(marker),
        (false, false) => {
            std::fs::create_dir_all(data_dir)?;
            std::fs::write(
                marker,
                "Usage counts are off (Settings > General > Privacy).\n",
            )
        }
        _ => Ok(()),
    }
}

/// What this install would send, or `None` when the user opted out (no id is
/// created then) or the id cannot be kept.
pub fn counts(data_dir: &Path) -> Option<Counts> {
    if !sharing(data_dir) {
        return None;
    }
    Some(Counts {
        id: install_id(data_dir)?,
        version: env!("CARGO_PKG_VERSION").into(),
        os: os_version(),
        arch: arch().into(),
    })
}

/// This install's random id, created on first use. A missing or damaged file
/// gets a new id.
pub fn install_id(data_dir: &Path) -> Option<String> {
    let path = data_dir.join(INSTALL_ID_FILE);
    if let Ok(saved) = std::fs::read_to_string(&path) {
        let saved = saved.trim();
        if uuid::Uuid::parse_str(saved).is_ok_and(|id| id.get_version_num() == 4) {
            return Some(saved.to_ascii_lowercase());
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    std::fs::create_dir_all(data_dir).ok()?;
    // Write beside and rename, so a crash never leaves half an id.
    let partial = data_dir.join(format!("{INSTALL_ID_FILE}.partial"));
    std::fs::write(&partial, format!("{id}\n")).ok()?;
    std::fs::rename(&partial, &path).ok()?;
    Some(id)
}

/// Whether this run counts: the installed app's data folder in a release
/// build, unless `MONOCODE_USAGE_COUNTS` says otherwise.
pub fn counted(data_dir: &Path) -> bool {
    match std::env::var("MONOCODE_USAGE_COUNTS").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => !cfg!(debug_assertions) && data_dir == crate::app_dirs::installed_data_dir(),
    }
}

/// The macOS version ("26.1"); empty where it is unknown.
pub fn os_version() -> String {
    #[cfg(target_os = "macos")]
    {
        let mut buffer = [0u8; 64];
        let mut size = buffer.len();
        // SAFETY: the name is NUL-terminated and the buffer and its size match.
        let status = unsafe {
            libc::sysctlbyname(
                c"kern.osproductversion".as_ptr(),
                buffer.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if status == 0 {
            let text = &buffer[..size.min(buffer.len())];
            let text = text.split(|b| *b == 0).next().unwrap_or_default();
            return String::from_utf8_lossy(text).trim().to_string();
        }
    }
    String::new()
}

/// The CPU architecture as Apple names it: "arm64" or "x86_64".
pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    }
}

/// Sends one heartbeat. Returns the HTTP status; any failure is the caller's
/// to ignore.
pub fn send_heartbeat(url: &str, counts: &Counts) -> Result<u16, String> {
    let agent = ureq::AgentBuilder::new().timeout(TIMEOUT).build();
    match agent
        .post(url)
        .set("Content-Type", "application/json")
        .set("User-Agent", &format!("SOCode/{}", counts.version))
        .send_string(&counts.heartbeat_body())
    {
        Ok(response) => Ok(response.status()),
        Err(ureq::Error::Status(status, _)) => Ok(status),
        Err(error) => Err(error.to_string()),
    }
}

/// Starts the heartbeat for this run, once: a background thread that sends
/// one shortly after launch and then every [`HEARTBEAT_INTERVAL`], each time
/// only while the user shares usage counts. Silent on failure; a failed
/// heartbeat is not retried before the next one is due. Does nothing for a
/// run that does not count ([`counted`]).
pub fn start_heartbeat(data_dir: PathBuf) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if !counted(&data_dir) || STARTED.set(()).is_err() {
        return;
    }
    let url = std::env::var("MONOCODE_USAGE_URL").unwrap_or_else(|_| HEARTBEAT_URL.into());
    let _ = std::thread::Builder::new()
        .name("usage-heartbeat".into())
        .spawn(move || {
            std::thread::sleep(FIRST_HEARTBEAT);
            loop {
                if let Some(counts) = counts(&data_dir) {
                    let _ = send_heartbeat(&url, &counts);
                }
                std::thread::sleep(HEARTBEAT_INTERVAL);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn install_id_is_a_random_v4_uuid_kept_in_the_data_folder() {
        let dir = tempfile::tempdir().unwrap();
        let id = install_id(dir.path()).unwrap();
        let parsed = uuid::Uuid::parse_str(&id).unwrap();
        assert_eq!(parsed.get_version_num(), 4);
        assert_eq!(install_id(dir.path()).unwrap(), id);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("install-id"))
                .unwrap()
                .trim(),
            id
        );
        let other = tempfile::tempdir().unwrap();
        assert_ne!(install_id(other.path()).unwrap(), id);
    }

    #[test]
    fn a_damaged_install_id_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("install-id"), "not an id").unwrap();
        let id = install_id(dir.path()).unwrap();
        assert!(uuid::Uuid::parse_str(&id).is_ok());
        assert_eq!(install_id(dir.path()).unwrap(), id);
    }

    #[test]
    fn opting_out_sends_nothing_and_creates_no_id() {
        let dir = tempfile::tempdir().unwrap();
        assert!(sharing(dir.path()));
        set_sharing(dir.path(), false).unwrap();
        assert!(!sharing(dir.path()));
        assert_eq!(counts(dir.path()), None);
        assert!(!dir.path().join("install-id").exists());
        set_sharing(dir.path(), false).unwrap();
        set_sharing(dir.path(), true).unwrap();
        assert!(sharing(dir.path()));
        assert!(counts(dir.path()).is_some());
    }

    #[test]
    fn feed_parameters_and_heartbeat_carry_only_the_four_values() {
        let dir = tempfile::tempdir().unwrap();
        let counts = counts(dir.path()).unwrap();
        let keys: Vec<_> = counts.parameters().into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["id", "v", "os", "arch"]);
        let body: serde_json::Value = serde_json::from_str(&counts.heartbeat_body()).unwrap();
        let object = body.as_object().unwrap();
        assert_eq!(object.len(), 4);
        assert_eq!(object["id"], counts.id.as_str());
        assert_eq!(object["v"], env!("CARGO_PKG_VERSION"));
        assert!(
            ["arm64", "x86_64"].contains(&object["arch"].as_str().unwrap())
                || !cfg!(target_os = "macos")
        );
        #[cfg(target_os = "macos")]
        assert!(
            object["os"]
                .as_str()
                .unwrap()
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit()),
            "{body}"
        );
    }

    #[test]
    fn a_temporary_data_folder_is_not_counted_in_tests() {
        // Tests are debug builds on a temporary folder: never counted unless
        // the environment asks for it.
        let dir = tempfile::tempdir().unwrap();
        if std::env::var_os("MONOCODE_USAGE_COUNTS").is_none() {
            assert!(!counted(dir.path()));
            assert!(feed_parameters(dir.path()).is_empty());
        }
    }

    #[test]
    fn heartbeat_posts_json_to_a_local_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 4096];
            // Headers, then a body of Content-Length bytes.
            loop {
                let n = stream.read(&mut chunk).unwrap();
                request.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&request).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length || n == 0 {
                        break;
                    }
                }
            }
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .unwrap();
            String::from_utf8(request).unwrap()
        });
        let counts = Counts {
            id: "3b241101-e2bb-4255-8caf-4136c566a962".into(),
            version: "0.1.0".into(),
            os: "26.1".into(),
            arch: "arm64".into(),
        };
        let status = send_heartbeat(&format!("http://{address}/v1/heartbeat"), &counts).unwrap();
        assert_eq!(status, 204);
        let request = server.join().unwrap();
        assert!(
            request.starts_with("POST /v1/heartbeat HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(request
            .to_ascii_lowercase()
            .contains("content-type: application/json"));
        let body = &request[request.find("\r\n\r\n").unwrap() + 4..];
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body).unwrap(),
            serde_json::json!({"id": counts.id, "v": "0.1.0", "os": "26.1", "arch": "arm64"})
        );
    }

    #[test]
    fn an_unreachable_server_is_an_error_not_a_panic() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let counts = Counts {
            id: "id".into(),
            version: "0".into(),
            os: String::new(),
            arch: "arm64".into(),
        };
        assert!(send_heartbeat(&format!("http://{address}/v1/heartbeat"), &counts).is_err());
    }
}

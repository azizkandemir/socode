//! A consistent copy of the database before its schema changes. The
//! app's schema changes are small upgrades that run when a table is
//! first used (`ALTER TABLE … ADD COLUMN` when a column is missing, a new
//! `CREATE TABLE IF NOT EXISTS`, the settings sidecar's import), so there is
//! no list of migrations to compare against. Instead the database records the
//! [`SCHEMA_REVISION`] it was last opened with; a database from a lower
//! revision has migrations pending, and is copied before it is opened.
//!
//! **Adding a migration means raising [`SCHEMA_REVISION`]** (with a line
//! below saying what it adds), or that release takes no backup.
//!
//! The copies are `VACUUM INTO` snapshots (consistent even with a WAL), in
//! `<data>/backups/socode-<from version>-<YYYYmmdd-HHMMSS>.db` (named after the
//! database file, so `monocode-…` before 2026-12-08), with the
//! settings sidecar beside it under the same name plus `.gpui.sqlite3`. The
//! newest [`KEEP`] are kept. A failed copy is logged and the app opens the
//! database anyway.
use super::Store;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::path::{Path, PathBuf};

/// The schema the app's code expects.
///
/// 1: the revision stamp itself (databases from before it count as 0).
pub const SCHEMA_REVISION: u32 = 1;
/// How many backups stay in `<data>/backups`.
pub const KEEP: usize = 3;

/// The settings keys of the stamp, in the settings sidecar.
const REVISION_KEY: &str = "schema-revision";
const VERSION_KEY: &str = "schema-app-version";
/// The sidecar beside a desktop database (`store/shared/settings.rs`).
const SIDECAR_SUFFIX: &str = ".gpui.sqlite3";

/// Whether opening the database would migrate it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pending {
    /// No database yet: it is created with the current schema.
    Fresh,
    /// Already at (or past) this build's revision.
    Current,
    /// Migrations would run on a database last opened by `from_version`
    /// ("unknown" before the stamp existed).
    Migrations { from_version: String },
}

fn sidecar(database: &Path) -> PathBuf {
    let name = database.file_name().unwrap_or_default().to_string_lossy();
    database.with_file_name(format!("{name}{SIDECAR_SUFFIX}"))
}

/// The revision and app version a database was last opened with.
fn stamp(database: &Path) -> (u32, Option<String>) {
    let read = || -> rusqlite::Result<(u32, Option<String>)> {
        let conn = Connection::open_with_flags(
            sidecar(database),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let value = |key: &str| {
            conn.query_row("SELECT value FROM settings WHERE key=?1", [key], |row| {
                row.get::<_, String>(0)
            })
            .optional()
        };
        let revision = value(REVISION_KEY)?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        Ok((revision, value(VERSION_KEY)?))
    };
    // No sidecar, or one from before its settings table: revision 0.
    read().unwrap_or((0, None))
}

/// Whether opening `database` would run migrations.
pub fn pending(database: &Path) -> Pending {
    if database == Path::new(":memory:") || !database.exists() {
        return Pending::Fresh;
    }
    let (revision, version) = stamp(database);
    if revision >= SCHEMA_REVISION {
        return Pending::Current;
    }
    Pending::Migrations {
        from_version: version.unwrap_or_else(|| "unknown".into()),
    }
}

/// The part of a version that may go into a file name.
fn file_safe(version: &str) -> String {
    let safe: String = version
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '+' => c,
            _ => '_',
        })
        .collect();
    if safe.is_empty() {
        "unknown".into()
    } else {
        safe
    }
}

/// The database's name without `.db` ("monocode").
fn stem(database: &Path) -> String {
    let name = database.file_name().unwrap_or_default().to_string_lossy();
    name.strip_suffix(".db").unwrap_or(&name).to_string()
}

/// Copies `database` (and its settings sidecar) into `folder`, named after
/// the version that last opened it and `stamp` (`YYYYmmdd-HHMMSS`), then
/// keeps the newest [`KEEP`]. Returns the files written.
pub fn backup(
    database: &Path,
    folder: &Path,
    from_version: &str,
    stamp: &str,
) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let name = format!("{}-{}-{stamp}.db", stem(database), file_safe(from_version));
    let mut sources = vec![(database.to_path_buf(), folder.join(&name))];
    let side = sidecar(database);
    if side.exists() {
        sources.push((side, folder.join(format!("{name}{SIDECAR_SUFFIX}"))));
    }
    let mut written = Vec::new();
    for (source, target) in sources {
        if target.exists() {
            // Taken in this same second already.
            continue;
        }
        // Into a partial name, so pruning and a restore never see half a copy.
        let partial = target.with_extension("partial");
        let _ = std::fs::remove_file(&partial);
        let copy = || -> rusqlite::Result<()> {
            // Read-write without create: a read-only handle cannot open a WAL
            // database whose shared-memory file is missing. VACUUM INTO
            // changes nothing in the source.
            let conn = Connection::open_with_flags(
                &source,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            conn.busy_timeout(std::time::Duration::from_secs(5))?;
            conn.execute("VACUUM INTO ?1", [partial.to_string_lossy()])?;
            Ok(())
        };
        if let Err(error) = copy() {
            let _ = std::fs::remove_file(&partial);
            return Err(format!("{}: {error}", source.display()));
        }
        std::fs::rename(&partial, &target).map_err(|e| e.to_string())?;
        written.push(target);
    }
    prune(folder, &stem(database), KEEP);
    Ok(written)
}

/// Deletes all but the newest `keep` backups of `stem` in `folder`, each with
/// its sidecar. Newest by the time in the name.
pub fn prune(folder: &Path, stem: &str, keep: usize) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let prefix = format!("{stem}-");
    let mut backups: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let rest = name.strip_prefix(&prefix)?.strip_suffix(".db")?;
            // `<version>-<YYYYmmdd>-<HHMMSS>`; the version may hold dashes.
            let time = rest.get(rest.len().checked_sub(15)?..)?;
            let valid = time.len() == 15
                && time.as_bytes()[8] == b'-'
                && time
                    .bytes()
                    .enumerate()
                    .all(|(i, b)| i == 8 || b.is_ascii_digit());
            valid.then(|| (time.to_string(), entry.path()))
        })
        .collect();
    backups.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, path) in backups.into_iter().skip(keep) {
        let _ = std::fs::remove_file(&path);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let _ = std::fs::remove_file(path.with_file_name(format!("{name}{SIDECAR_SUFFIX}")));
    }
}

/// Records this build's revision and version in an open store; a newer
/// build's higher revision stays.
pub fn record(store: &Store, app_version: &str) -> Result<(), String> {
    let saved = store
        .setting(REVISION_KEY)?
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);
    if saved <= SCHEMA_REVISION {
        store.save_setting(REVISION_KEY, &SCHEMA_REVISION.to_string())?;
        store.save_setting(VERSION_KEY, app_version)?;
    }
    Ok(())
}

impl Store {
    /// [`Store::open_monocode`] for the app: backs the database up first when
    /// migrations are pending (into `backups` beside it), then records this
    /// build's schema revision. A failed backup is logged, never fatal.
    pub fn open_monocode_with_backup(path: &Path, app_version: &str) -> Result<Self, String> {
        if let Pending::Migrations { from_version } = pending(path) {
            let folder = path.parent().unwrap_or(Path::new(".")).join("backups");
            let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
            match backup(path, &folder, &from_version, &stamp) {
                Ok(files) => {
                    if let Some(first) = files.first() {
                        eprintln!(
                            "Backed up the database before migrating it: {}",
                            first.display()
                        );
                    }
                }
                Err(error) => eprintln!(
                    "Cannot back up {} before migrating it ({error}); opening it anyway.",
                    path.display()
                ),
            }
        }
        let store = Self::open_monocode(path)?;
        if let Err(error) = record(&store, app_version) {
            eprintln!("Cannot record the database's schema revision: {error}");
        }
        Ok(store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backups(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(folder)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn a_fresh_database_takes_no_backup_and_is_stamped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("monocode.db");
        assert_eq!(pending(&path), Pending::Fresh);
        drop(Store::open_monocode_with_backup(&path, "0.1.0").unwrap());
        assert!(!dir.path().join("backups").exists());
        assert_eq!(pending(&path), Pending::Current);
        assert_eq!(stamp(&path), (SCHEMA_REVISION, Some("0.1.0".into())));
    }

    #[test]
    fn nothing_pending_takes_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("monocode.db");
        drop(Store::open_monocode_with_backup(&path, "0.1.0").unwrap());
        drop(Store::open_monocode_with_backup(&path, "0.2.0").unwrap());
        assert!(!dir.path().join("backups").exists());
        assert_eq!(stamp(&path).1.as_deref(), Some("0.2.0"));
    }

    #[test]
    fn a_pending_migration_backs_up_a_consistent_copy_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("monocode.db");
        {
            let store = Store::open_monocode(&path).unwrap();
            store.save_setting("workspace", "saved tabs").unwrap();
            store.save_setting(VERSION_KEY, "0.1.0").unwrap();
            store.save_setting(REVISION_KEY, "0").unwrap();
            // Kept open: the committed rows may still sit in the WAL.
            assert_eq!(
                pending(&path),
                Pending::Migrations {
                    from_version: "0.1.0".into()
                }
            );
            drop(Store::open_monocode_with_backup(&path, "0.2.0").unwrap());
        }
        let names = backups(&dir.path().join("backups"));
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names[0].starts_with("monocode-0.1.0-") && names[0].ends_with(".db"));
        assert_eq!(names[1], format!("{}{SIDECAR_SUFFIX}", names[0]));
        let copy = dir.path().join("backups").join(&names[1]);
        let conn = Connection::open(&copy).unwrap();
        let value: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key='workspace'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(value, "saved tabs");
        let main = Connection::open(dir.path().join("backups").join(&names[0])).unwrap();
        let tables: i64 = main
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name='sessions'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 1);
        assert_eq!(pending(&path), Pending::Current);
    }

    #[test]
    fn a_database_from_before_the_stamp_counts_as_pending() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("monocode.db");
        drop(Store::open_monocode(&path).unwrap());
        assert_eq!(
            pending(&path),
            Pending::Migrations {
                from_version: "unknown".into()
            }
        );
        // A legacy installation without the sidecar too.
        std::fs::remove_file(sidecar(&path)).unwrap();
        assert!(matches!(pending(&path), Pending::Migrations { .. }));
        let written = backup(
            &path,
            &dir.path().join("backups"),
            "unknown",
            "20261206-120000",
        )
        .unwrap();
        assert_eq!(written.len(), 1);
        assert!(written[0].ends_with("monocode-unknown-20261206-120000.db"));
    }

    #[test]
    fn a_newer_builds_revision_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("monocode.db");
        let store = Store::open_monocode(&path).unwrap();
        store
            .save_setting(REVISION_KEY, &(SCHEMA_REVISION + 5).to_string())
            .unwrap();
        record(&store, "0.0.1").unwrap();
        drop(store);
        assert_eq!(stamp(&path).0, SCHEMA_REVISION + 5);
        assert_eq!(pending(&path), Pending::Current);
    }

    #[test]
    fn pruning_keeps_the_newest_three_with_their_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("monocode.db");
        drop(Store::open_monocode(&path).unwrap());
        let folder = dir.path().join("backups");
        let stamps = [
            ("0.1.0", "20261201-100000"),
            ("0.1.0-beta.1", "20261202-100000"),
            ("0.2.0", "20261203-100000"),
            ("0.3.0", "20261204-100000"),
            ("0.4.0", "20261205-100000"),
        ];
        for (version, stamp) in stamps {
            backup(&path, &folder, version, stamp).unwrap();
        }
        std::fs::write(folder.join("notes.txt"), "kept").unwrap();
        let names = backups(&folder);
        assert_eq!(
            names,
            [
                "monocode-0.2.0-20261203-100000.db",
                "monocode-0.2.0-20261203-100000.db.gpui.sqlite3",
                "monocode-0.3.0-20261204-100000.db",
                "monocode-0.3.0-20261204-100000.db.gpui.sqlite3",
                "monocode-0.4.0-20261205-100000.db",
                "monocode-0.4.0-20261205-100000.db.gpui.sqlite3",
                "notes.txt",
            ]
        );
    }

    #[test]
    fn a_failed_backup_does_not_stop_the_database_from_opening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("monocode.db");
        drop(Store::open_monocode(&path).unwrap());
        // A file where the backups folder should be.
        std::fs::write(dir.path().join("backups"), "in the way").unwrap();
        let store = Store::open_monocode_with_backup(&path, "0.2.0").unwrap();
        assert!(store.sessions().is_ok());
        drop(store);
        assert_eq!(pending(&path), Pending::Current);
    }
}

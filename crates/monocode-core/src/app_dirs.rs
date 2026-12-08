//! The app's data folders, and the one-time move from the names SOCode had as
//! a fork of MonoCode (renamed on 2026-12-06).
//!
//! | Data | Folder | Before |
//! |---|---|---|
//! | Installed (release builds) | `SOCode` | `com.monocode.desktop` |
//! | Development | `SOCode Development` | `Monocode Development` |
//!
//! Both sit under macOS's Application Support, Linux's XDG data directory, or
//! Windows' `%APPDATA%` (installed) and `%LOCALAPPDATA%` (development).
//!
//! At startup, before the database or Chromium's profile opens, [`move_dir`]
//! renames the old folder to the new name when only the old one exists,
//! [`copy_development_items`] copies the files release builds used to keep in
//! the development folder into the installed one, and [`migrate_keychain`]
//! moves the Keychain items of the old services (`dev.usemono.gpui.*`,
//! `com.monocode.db`) to the new ones (`dev.socode.desktop.*`), and Chromium's
//! Safe Storage item from the account `Monocode` to `SOCode`, once per data
//! folder.

use std::path::{Path, PathBuf};

/// The installed app's data folder name.
pub const INSTALLED_DIR: &str = "SOCode";
/// The development data folder name.
pub const DEVELOPMENT_DIR: &str = "SOCode Development";
/// The installed data folder before 2026-12-06 (the earlier desktop app's bundle identifier).
pub const LEGACY_INSTALLED_DIR: &str = "com.monocode.desktop";
/// The development data folder before 2026-12-06.
pub const LEGACY_DEVELOPMENT_DIR: &str = "Monocode Development";

/// Keychain services before 2026-12-06, and the ones that replace them.
pub const LEGACY_PLUGINS_SERVICE: &str = "dev.usemono.gpui.plugins";
pub const LEGACY_BROWSER_PASSWORDS_SERVICE: &str = "dev.usemono.gpui.browser-passwords";
pub const LEGACY_DB_SERVICE: &str = "com.monocode.db";

/// Written into a data folder once its plugin and browser Keychain items were
/// moved.
pub const KEYCHAIN_MARKER: &str = ".socode-keychain-migrated";
/// Written into a data folder once its data source passwords were moved. A
/// marker of its own, so the step runs once also where [`KEYCHAIN_MARKER`]
/// was written before it existed.
pub const KEYCHAIN_DB_MARKER: &str = ".socode-keychain-db-migrated";

/// Written into a data folder once Chromium's Safe Storage item was given
/// its new account ([`Services::browser_storage`]).
pub const KEYCHAIN_BROWSER_STORAGE_MARKER: &str = ".socode-keychain-browser-storage-migrated";

/// The account of Chromium's Safe Storage item (the key its cookies and
/// site storage are encrypted with) before 2026-12-08, and after. The
/// service, `SOCode Browser Safe Storage`, did not change.
pub const LEGACY_BROWSER_STORAGE_ACCOUNT: &str = "Monocode";
pub const BROWSER_STORAGE_ACCOUNT: &str = "SOCode";
pub const BROWSER_STORAGE_SERVICE: &str = "SOCode Browser Safe Storage";

/// Written into the installed data folder once [`copy_development_items`] ran.
pub const DEVELOPMENT_ITEMS_MARKER: &str = ".socode-dev-items-copied";

/// What release builds kept in the development data folder until 2026-12-06,
/// relative to it: data sources, API view state, generated sounds, chat
/// backgrounds, project images, the prompt history and the monday.com
/// write-back ledger. They now live in the installed data folder.
pub const DEVELOPMENT_ITEMS: &[&str] = &[
    "db",
    "api",
    "sounds",
    "backgrounds",
    "project-images",
    "prompt-history.json",
    "integrations/monday/writeback.json",
];

fn home() -> PathBuf {
    crate::accounts::home().unwrap_or_default()
}

/// Where the installed app's data folder lives.
fn installed_base() -> PathBuf {
    #[cfg(target_os = "macos")]
    return home().join("Library/Application Support");
    #[cfg(windows)]
    return PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default());
    #[cfg(not(any(target_os = "macos", windows)))]
    return xdg_data_home();
}

/// Where the development data folder lives.
fn development_base() -> PathBuf {
    #[cfg(target_os = "macos")]
    return home().join("Library/Application Support");
    #[cfg(windows)]
    return PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default());
    #[cfg(not(any(target_os = "macos", windows)))]
    return xdg_data_home();
}

#[cfg(not(any(target_os = "macos", windows)))]
fn xdg_data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share"))
}

/// The installed app's data folder (release builds).
pub fn installed_data_dir() -> PathBuf {
    installed_base().join(INSTALLED_DIR)
}

/// [`installed_data_dir`] before 2026-12-06.
pub fn legacy_installed_data_dir() -> PathBuf {
    installed_base().join(LEGACY_INSTALLED_DIR)
}

/// The development data folder (without `MONOCODE_NATIVE_DATA_DIR`).
pub fn development_data_dir() -> PathBuf {
    development_base().join(DEVELOPMENT_DIR)
}

/// [`development_data_dir`] before 2026-12-06.
pub fn legacy_development_data_dir() -> PathBuf {
    development_base().join(LEGACY_DEVELOPMENT_DIR)
}

/// What [`move_dir`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum DirMove {
    /// The old folder now has the new name.
    Moved,
    /// The new folder already exists (moved earlier, or made new); the old
    /// one, if any, is left as it is.
    Kept { old_left: bool },
    /// Neither exists: a fresh install.
    Fresh,
    /// The rename failed; the old folder is untouched and the app starts with
    /// the new (empty) one.
    Failed(String),
}

/// Renames `old` to `new` when `new` does not exist and `old` does. Never
/// merges and never deletes: when both exist, `new` wins and `old` stays.
pub fn move_dir(old: &Path, new: &Path) -> DirMove {
    if new.exists() {
        return DirMove::Kept {
            old_left: old.exists(),
        };
    }
    if !old.is_dir() {
        return DirMove::Fresh;
    }
    if let Some(parent) = new.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return DirMove::Failed(e.to_string());
        }
    }
    match std::fs::rename(old, new) {
        Ok(()) => DirMove::Moved,
        Err(e) => DirMove::Failed(e.to_string()),
    }
}

/// [`move_dir`], reported on standard error. Returns whether the old folder
/// was moved.
pub fn move_dir_logged(old: &Path, new: &Path) -> bool {
    match move_dir(old, new) {
        DirMove::Moved => {
            eprintln!(
                "Moved the data folder {} to {}.",
                old.display(),
                new.display()
            );
            true
        }
        DirMove::Kept { old_left: true } => {
            eprintln!(
                "Both {} and {} exist; using the second and leaving the first untouched.",
                old.display(),
                new.display()
            );
            false
        }
        DirMove::Kept { old_left: false } | DirMove::Fresh => false,
        DirMove::Failed(why) => {
            eprintln!(
                "Cannot move the data folder {} to {}: {why}. It is left in place.",
                old.display(),
                new.display()
            );
            false
        }
    }
}

/// The database's file name in a data folder.
pub const DATABASE: &str = "socode.db";
/// The database's file name before 2026-12-08.
pub const LEGACY_DATABASE: &str = "monocode.db";

/// What sits beside a database under its name plus a suffix, moved with it:
/// SQLite's journal files, the settings sidecar (and its own journal, and the
/// JSON file it replaced), and the conversations' files
/// (`store/thread_files.rs`).
pub const DATABASE_COMPANIONS: &[&str] = &[
    "-wal",
    "-shm",
    ".gpui.sqlite3",
    ".gpui.sqlite3-wal",
    ".gpui.sqlite3-shm",
    ".gpui.json",
    ".threads",
];

/// The database in `dir`: `socode.db`, or `monocode.db` when only that one
/// exists (a folder [`rename_database`] has not renamed, or could not).
pub fn database_in(dir: &Path) -> PathBuf {
    let current = dir.join(DATABASE);
    let legacy = dir.join(LEGACY_DATABASE);
    if !current.exists() && legacy.exists() {
        legacy
    } else {
        current
    }
}

/// What [`rename_database`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum DatabaseRename {
    /// `monocode.db` and its companions are now `socode.db` and its.
    Renamed,
    /// Nothing to do: `socode.db` exists, or there is no `monocode.db`.
    Nothing,
    /// A rename failed. Whatever was renamed stays renamed (the next start
    /// goes on from there); the app opens `monocode.db` meanwhile.
    Failed(String),
}

/// Renames `dir`'s `monocode.db` to `socode.db`, with every companion
/// ([`DATABASE_COMPANIONS`]), before anything opens it. Only while
/// `socode.db` does not exist; never merges, never deletes.
///
/// The database itself goes last: until it is renamed, the next start
/// finds `monocode.db` and finishes the job, skipping what already moved.
/// Conversations keep absolute paths to their files, so the old threads
/// folder name stays as a link to the new one.
pub fn rename_database(dir: &Path) -> DatabaseRename {
    let old = dir.join(LEGACY_DATABASE);
    let new = dir.join(DATABASE);
    if new.exists() || !old.is_file() {
        return DatabaseRename::Nothing;
    }
    let with = |path: &Path, suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    for suffix in DATABASE_COMPANIONS {
        let (from, to) = (with(&old, suffix), with(&new, suffix));
        // `symlink_metadata`: the threads link left by an earlier run is
        // there, not missing.
        if from.symlink_metadata().is_err() || to.symlink_metadata().is_ok() {
            continue;
        }
        if from.is_symlink() {
            continue;
        }
        if let Err(e) = std::fs::rename(&from, &to) {
            return DatabaseRename::Failed(format!("{}: {e}", from.display()));
        }
    }
    let (old_threads, new_threads) = (with(&old, ".threads"), with(&new, ".threads"));
    if old_threads.symlink_metadata().is_err() && new_threads.is_dir() {
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(format!("{DATABASE}.threads"), &old_threads);
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(&new_threads, &old_threads);
        if let Err(e) = linked {
            // Pasted images of older conversations would not show; the
            // database is still worth renaming.
            eprintln!(
                "Cannot link {} to {}: {e}",
                old_threads.display(),
                new_threads.display()
            );
        }
    }
    match std::fs::rename(&old, &new) {
        Ok(()) => DatabaseRename::Renamed,
        Err(e) => DatabaseRename::Failed(format!("{}: {e}", old.display())),
    }
}

/// [`rename_database`], reported on standard error.
pub fn rename_database_logged(dir: &Path) {
    match rename_database(dir) {
        DatabaseRename::Renamed => eprintln!(
            "Renamed {} to {}.",
            dir.join(LEGACY_DATABASE).display(),
            dir.join(DATABASE).display()
        ),
        DatabaseRename::Nothing => {}
        DatabaseRename::Failed(why) => eprintln!(
            "Cannot rename the database in {}: {why}. It is opened under its old name.",
            dir.display()
        ),
    }
}

/// One Keychain item: service and account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub service: String,
    pub account: String,
}

impl Item {
    pub fn new(service: &str, account: &str) -> Self {
        Self {
            service: service.to_owned(),
            account: account.to_owned(),
        }
    }
}

/// The credential store the migration works on: the Keychain in the app, a
/// map in tests.
pub trait Secrets {
    /// `Ok(None)` when there is no such item.
    fn get(&self, item: &Item) -> Result<Option<String>, String>;
    fn set(&self, item: &Item, value: &str) -> Result<(), String>;
    /// Deleting a missing item is not an error.
    fn delete(&self, item: &Item) -> Result<(), String>;
}

/// The OS credential store ([`crate::credentials`]).
pub struct OsSecrets;

impl Secrets for OsSecrets {
    fn get(&self, item: &Item) -> Result<Option<String>, String> {
        let entry =
            crate::credentials::entry(&item.service, &item.account).map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn set(&self, item: &Item, value: &str) -> Result<(), String> {
        crate::credentials::entry(&item.service, &item.account)
            .and_then(|entry| entry.set_password(value))
            .map_err(|e| e.to_string())
    }

    fn delete(&self, item: &Item) -> Result<(), String> {
        let entry =
            crate::credentials::entry(&item.service, &item.account).map_err(|e| e.to_string())?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// What happened to one item.
#[derive(Debug, PartialEq, Eq)]
pub enum ItemMove {
    /// No old item.
    Absent,
    /// Copied to the new item; the old one deleted.
    Moved,
    /// The new item already held the same value; the old one deleted.
    AlreadyMoved,
    /// The new item holds another value: both are kept.
    Conflict,
    /// Something failed; the old item is kept. `copied` when the new item was
    /// written but the old one could not be deleted.
    Failed { copied: bool, why: String },
}

/// Moves `old` to `new`: copies it unless `new` exists, and deletes `old`
/// only once `new` holds its value. Never loses a value.
pub fn move_item(secrets: &dyn Secrets, old: &Item, new: &Item) -> ItemMove {
    let value = match secrets.get(old) {
        Ok(Some(value)) => value,
        Ok(None) => return ItemMove::Absent,
        Err(why) => {
            return ItemMove::Failed {
                copied: false,
                why: format!("reading the old item: {why}"),
            }
        }
    };
    let outcome = match secrets.get(new) {
        Ok(Some(existing)) if existing == value => ItemMove::AlreadyMoved,
        Ok(Some(_)) => return ItemMove::Conflict,
        Ok(None) => match secrets.set(new, &value) {
            Ok(()) => ItemMove::Moved,
            Err(why) => {
                return ItemMove::Failed {
                    copied: false,
                    why: format!("writing the new item: {why}"),
                }
            }
        },
        Err(why) => {
            return ItemMove::Failed {
                copied: false,
                why: format!("reading the new item: {why}"),
            }
        }
    };
    // Make sure the new item reads back before the old one goes.
    if secrets.get(new).ok().flatten().as_deref() != Some(value.as_str()) {
        return ItemMove::Failed {
            copied: false,
            why: "the new item did not read back".into(),
        };
    }
    match secrets.delete(old) {
        Ok(()) => outcome,
        Err(why) => ItemMove::Failed {
            copied: true,
            why: format!("deleting the old item: {why}"),
        },
    }
}

/// The Keychain services one migration works on.
#[derive(Clone, Debug)]
pub struct Services {
    pub old_plugins: String,
    pub new_plugins: String,
    pub old_browser_passwords: String,
    pub new_browser_passwords: String,
    pub old_db: String,
    pub new_db: String,
    /// Chromium's Safe Storage item, old → new. `None` where the browser
    /// does not use the Keychain (development builds encrypt with a fixed
    /// key), so they neither ask for the item nor move it from under the
    /// installed app.
    pub browser_storage: Option<(Item, Item)>,
}

impl Default for Services {
    fn default() -> Self {
        Self {
            old_plugins: LEGACY_PLUGINS_SERVICE.into(),
            new_plugins: crate::plugin_host::secrets::SERVICE.into(),
            old_browser_passwords: LEGACY_BROWSER_PASSWORDS_SERVICE.into(),
            new_browser_passwords: crate::browser::passwords::keychain::KEYCHAIN_SERVICE.into(),
            old_db: LEGACY_DB_SERVICE.into(),
            new_db: crate::db::source::KEYRING_SERVICE.into(),
            browser_storage: Some((
                Item::new(BROWSER_STORAGE_SERVICE, LEGACY_BROWSER_STORAGE_ACCOUNT),
                Item::new(BROWSER_STORAGE_SERVICE, BROWSER_STORAGE_ACCOUNT),
            )),
        }
    }
}

/// The items of `data_dir` to move, old → new.
///
/// - The browser password vault key: its account is derived from the data
///   folder's path, so a folder moved from `legacy_dir` has its key under
///   `legacy_dir`'s account.
/// - Every plugin secret listed in `Plugin Data/<key>/secrets.json`.
pub fn keychain_items(
    data_dir: &Path,
    legacy_dir: Option<&Path>,
    services: &Services,
) -> Vec<(Item, Item)> {
    use crate::browser::passwords::keychain::account_for;
    let mut items = Vec::new();
    let new_account = account_for(Some(data_dir));
    let mut old_accounts = vec![account_for(Some(data_dir))];
    if let Some(legacy) = legacy_dir {
        old_accounts.insert(0, account_for(Some(legacy)));
    }
    old_accounts.dedup();
    for old_account in old_accounts {
        items.push((
            Item::new(&services.old_browser_passwords, &old_account),
            Item::new(&services.new_browser_passwords, &new_account),
        ));
    }
    let plugin_data = data_dir.join("Plugin Data");
    let mut keys: Vec<String> = std::fs::read_dir(&plugin_data)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    keys.sort();
    for key in keys {
        for name in
            crate::plugin_host::secrets::names(&crate::plugins::plugin_data_dir(data_dir, &key))
        {
            let account = format!("{key}/{name}");
            items.push((
                Item::new(&services.old_plugins, &account),
                Item::new(&services.new_plugins, &account),
            ));
        }
    }
    items
}

/// The data source passwords of `data_dir` to move, old → new (same
/// account). The service is not tied to a folder; its accounts are the one
/// item holding every password as a JSON map ([`VAULT_ACCOUNT`]), plus the
/// item per password that older versions kept: one per data source listed in
/// `db/datasources.json`, and one per tracker token (`integration:<id>`).
///
/// [`VAULT_ACCOUNT`]: crate::db::source::VAULT_ACCOUNT
pub fn db_keychain_items(data_dir: &Path, services: &Services) -> Vec<(Item, Item)> {
    let mut accounts = vec![crate::db::source::VAULT_ACCOUNT.to_owned()];
    accounts.extend(
        crate::db::source::DataSourceStore::new(&data_dir.join("db"))
            .load()
            .into_iter()
            .map(|source| source.id)
            .filter(|id| !id.is_empty()),
    );
    accounts.extend(
        crate::integrations::Provider::ALL
            .iter()
            .map(|provider| provider.credential_id()),
    );
    let mut seen = std::collections::HashSet::new();
    accounts.retain(|account| seen.insert(account.clone()));
    accounts
        .into_iter()
        .map(|account| {
            (
                Item::new(&services.old_db, &account),
                Item::new(&services.new_db, &account),
            )
        })
        .collect()
}

/// Moves `data_dir`'s Keychain items to the new services, once per step: a
/// marker in the folder records that a step ran, failed items included
/// ([`KEYCHAIN_MARKER`] for plugin secrets and the browser vault key,
/// [`KEYCHAIN_DB_MARKER`] for data source passwords,
/// [`KEYCHAIN_BROWSER_STORAGE_MARKER`] for Chromium's Safe Storage item). Reading an item the
/// earlier app made may make macOS ask once for access; a refused item stays
/// where it was. Delete a marker to try its step again.
///
/// Returns `false` when every step had already run.
pub fn migrate_keychain(
    secrets: &dyn Secrets,
    data_dir: &Path,
    legacy_dir: Option<&Path>,
    services: &Services,
) -> bool {
    let mut ran = false;
    let marker = data_dir.join(KEYCHAIN_MARKER);
    if !marker.exists() {
        move_items_once(
            secrets,
            &marker,
            keychain_items(data_dir, legacy_dir, services),
        );
        ran = true;
    }
    let marker = data_dir.join(KEYCHAIN_DB_MARKER);
    if !marker.exists() {
        move_items_once(secrets, &marker, db_keychain_items(data_dir, services));
        ran = true;
    }
    if let Some((old, new)) = &services.browser_storage {
        let marker = data_dir.join(KEYCHAIN_BROWSER_STORAGE_MARKER);
        if !marker.exists() {
            move_items_once(secrets, &marker, vec![(old.clone(), new.clone())]);
            ran = true;
        }
    }
    ran
}

/// Moves `items`, logs what did not move, and writes `marker` with a line
/// per item that existed.
fn move_items_once(secrets: &dyn Secrets, marker: &Path, items: Vec<(Item, Item)>) {
    let mut report = Vec::new();
    for (old, new) in items {
        let outcome = move_item(secrets, &old, &new);
        match &outcome {
            ItemMove::Absent | ItemMove::Moved | ItemMove::AlreadyMoved => {}
            ItemMove::Conflict => eprintln!(
                "Keychain: {}/{} and {}/{} differ; both are kept.",
                old.service, old.account, new.service, new.account
            ),
            ItemMove::Failed { why, .. } => eprintln!(
                "Keychain: cannot move {}/{} to {}: {why}. The old item is kept.",
                old.service, old.account, new.service
            ),
        }
        if outcome != ItemMove::Absent {
            report.push(format!("{}\t{}\t{:?}\n", old.service, old.account, outcome));
        }
    }
    if let Some(folder) = marker.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    if let Err(e) = std::fs::write(marker, report.concat()) {
        eprintln!("Keychain: cannot write {}: {e}", marker.display());
    }
}

/// What [`copy_development_items`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ItemsCopy {
    /// Files copied, relative to the folders.
    pub copied: Vec<String>,
    /// Files left alone because the destination already had them.
    pub skipped: Vec<String>,
    /// Files or folders that could not be copied, with the reason.
    pub failed: Vec<(String, String)>,
}

/// Copies `items` (paths relative to the folders, see [`DEVELOPMENT_ITEMS`])
/// from the development folder `development` into the installed folder
/// `installed`, once: [`DEVELOPMENT_ITEMS_MARKER`] in `installed` records
/// that it ran, with a short log. Returns `None` when the marker was there.
///
/// It only copies: `development` is never changed, so development builds
/// keep using it. A file that already exists in `installed` is kept, and a
/// folder that exists in both is merged file by file. A file that fails is
/// logged and skipped; the rest still copy, and the marker is still written
/// (delete it to try again; the source is intact).
pub fn copy_development_items(
    development: &Path,
    installed: &Path,
    items: &[&str],
) -> Option<ItemsCopy> {
    let marker = installed.join(DEVELOPMENT_ITEMS_MARKER);
    if marker.exists() {
        return None;
    }
    let mut outcome = ItemsCopy::default();
    if development.is_dir() {
        for item in items {
            let from = development.join(item);
            if std::fs::symlink_metadata(&from).is_ok() {
                copy_tree(&from, &installed.join(item), Path::new(item), &mut outcome);
            }
        }
    }
    for (path, why) in &outcome.failed {
        eprintln!(
            "Cannot copy {} into {}: {why}. It stays in the development folder.",
            development.join(path).display(),
            installed.display()
        );
    }
    let mut log = format!(
        "From {}\nCopied {} files, kept {} existing files, {} failed.\n",
        development.display(),
        outcome.copied.len(),
        outcome.skipped.len(),
        outcome.failed.len()
    );
    for path in &outcome.copied {
        log.push_str(&format!("copied\t{path}\n"));
    }
    for path in &outcome.skipped {
        log.push_str(&format!("kept\t{path}\n"));
    }
    for (path, why) in &outcome.failed {
        log.push_str(&format!("failed\t{path}\t{why}\n"));
    }
    if let Err(e) = std::fs::create_dir_all(installed).and_then(|()| std::fs::write(&marker, log)) {
        eprintln!("Cannot write {}: {e}", marker.display());
    }
    Some(outcome)
}

/// Copies the file or folder `from` to `to` without replacing anything.
/// `relative` names it in the report. Symbolic links are skipped.
fn copy_tree(from: &Path, to: &Path, relative: &Path, outcome: &mut ItemsCopy) {
    let name = relative.to_string_lossy().into_owned();
    let meta = match std::fs::symlink_metadata(from) {
        Ok(meta) => meta,
        Err(e) => return outcome.failed.push((name, e.to_string())),
    };
    if meta.is_dir() {
        if let Err(e) = std::fs::create_dir_all(to) {
            return outcome.failed.push((name, e.to_string()));
        }
        let entries = match std::fs::read_dir(from) {
            Ok(entries) => entries,
            Err(e) => return outcome.failed.push((name, e.to_string())),
        };
        let mut names: Vec<_> = entries.flatten().map(|entry| entry.file_name()).collect();
        names.sort();
        for child in names {
            copy_tree(
                &from.join(&child),
                &to.join(&child),
                &relative.join(&child),
                outcome,
            );
        }
    } else if meta.is_file() {
        if std::fs::symlink_metadata(to).is_ok() {
            return outcome.skipped.push(name);
        }
        match copy_file(from, to) {
            Ok(()) => outcome.copied.push(name),
            Err(e) => outcome.failed.push((name, e.to_string())),
        }
    }
}

/// Copies through a temporary file next to `to`, so an interrupted copy never
/// leaves a partial file under the real name (which a later run would keep).
fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut temporary = to.as_os_str().to_owned();
    temporary.push(".socode-copy");
    let temporary = PathBuf::from(temporary);
    let result = std::fs::copy(from, &temporary).and_then(|_| {
        // Never replace a file that appeared meanwhile.
        if std::fs::symlink_metadata(to).is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "the destination appeared during the copy",
            ));
        }
        std::fs::rename(&temporary, to)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::HashMap};

    /// A data folder as an older build left it: the database with a write
    /// still in its WAL (as after a crash), the settings sidecar, and a
    /// pasted image under the threads folder.
    fn legacy_database(dir: &Path) {
        let path = dir.join(LEGACY_DATABASE);
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE t(v TEXT); INSERT INTO t VALUES ('kept');",
        )
        .unwrap();
        // Closing would fold the WAL into the database: copy the files
        // while the connection is open, as a crash leaves them.
        let snapshot = dir.join("snapshot");
        std::fs::create_dir(&snapshot).unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let name = format!("{LEGACY_DATABASE}{suffix}");
            std::fs::copy(dir.join(&name), snapshot.join(&name)).unwrap();
        }
        drop(conn);
        for suffix in ["", "-wal", "-shm"] {
            let name = format!("{LEGACY_DATABASE}{suffix}");
            let _ = std::fs::remove_file(dir.join(&name));
            std::fs::rename(snapshot.join(&name), dir.join(&name)).unwrap();
        }
        std::fs::remove_dir(&snapshot).unwrap();
        assert!(dir.join("monocode.db-wal").metadata().unwrap().len() > 0);
        std::fs::write(dir.join("monocode.db.gpui.sqlite3"), "settings").unwrap();
        let attachments = dir.join("monocode.db.threads/session/attachments");
        std::fs::create_dir_all(&attachments).unwrap();
        std::fs::write(attachments.join("pasted.png"), "image").unwrap();
    }

    fn value(database: &Path) -> String {
        rusqlite::Connection::open(database)
            .unwrap()
            .query_row("SELECT v FROM t", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn the_database_is_renamed_with_its_journal_sidecar_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        legacy_database(d);
        assert_eq!(database_in(d), d.join("monocode.db"));

        assert_eq!(rename_database(d), DatabaseRename::Renamed);
        assert!(!d.join("monocode.db").exists());
        assert!(!d.join("monocode.db-wal").exists());
        assert_eq!(database_in(d), d.join("socode.db"));
        // The write that was only in the WAL came along.
        assert_eq!(value(&d.join("socode.db")), "kept");
        assert_eq!(
            std::fs::read_to_string(d.join("socode.db.gpui.sqlite3")).unwrap(),
            "settings"
        );
        assert!(d
            .join("socode.db.threads/session/attachments/pasted.png")
            .is_file());
        // A path a conversation stored before still opens the file.
        assert!(d.join("monocode.db.threads").is_symlink());
        assert_eq!(
            std::fs::read_to_string(d.join("monocode.db.threads/session/attachments/pasted.png"))
                .unwrap(),
            "image"
        );

        assert_eq!(rename_database(d), DatabaseRename::Nothing);
    }

    #[test]
    fn an_interrupted_rename_is_finished_by_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        legacy_database(d);
        // The first start renamed the WAL and the threads folder, then stopped.
        std::fs::rename(d.join("monocode.db-wal"), d.join("socode.db-wal")).unwrap();
        std::fs::rename(d.join("monocode.db.threads"), d.join("socode.db.threads")).unwrap();

        assert_eq!(rename_database(d), DatabaseRename::Renamed);
        assert_eq!(value(&d.join("socode.db")), "kept");
        assert!(d.join("socode.db.gpui.sqlite3").is_file());
        assert!(d
            .join("monocode.db.threads/session/attachments/pasted.png")
            .is_file());
    }

    #[test]
    fn an_existing_socode_database_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("monocode.db"), "old").unwrap();
        std::fs::write(d.join("monocode.db.gpui.sqlite3"), "old settings").unwrap();
        std::fs::write(d.join("socode.db"), "new").unwrap();

        assert_eq!(rename_database(d), DatabaseRename::Nothing);
        assert_eq!(
            std::fs::read_to_string(d.join("monocode.db")).unwrap(),
            "old"
        );
        assert_eq!(std::fs::read_to_string(d.join("socode.db")).unwrap(), "new");
        assert!(d.join("monocode.db.gpui.sqlite3").is_file());
        assert_eq!(database_in(d), d.join("socode.db"));
    }

    #[test]
    fn a_fresh_folder_has_nothing_to_rename() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(rename_database(dir.path()), DatabaseRename::Nothing);
        assert_eq!(database_in(dir.path()), dir.path().join("socode.db"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[derive(Default)]
    struct Memory {
        items: RefCell<HashMap<(String, String), String>>,
        refuse_read: Option<String>,
        refuse_write: Option<String>,
        refuse_delete: Option<String>,
    }

    impl Memory {
        fn put(&self, service: &str, account: &str, value: &str) {
            self.items
                .borrow_mut()
                .insert((service.into(), account.into()), value.into());
        }
        fn value(&self, service: &str, account: &str) -> Option<String> {
            self.items
                .borrow()
                .get(&(service.to_owned(), account.to_owned()))
                .cloned()
        }
    }

    impl Secrets for Memory {
        fn get(&self, item: &Item) -> Result<Option<String>, String> {
            if self.refuse_read.as_deref() == Some(item.service.as_str()) {
                return Err("User canceled the operation.".into());
            }
            Ok(self.value(&item.service, &item.account))
        }
        fn set(&self, item: &Item, value: &str) -> Result<(), String> {
            if self.refuse_write.as_deref() == Some(item.service.as_str()) {
                return Err("refused".into());
            }
            self.put(&item.service, &item.account, value);
            Ok(())
        }
        fn delete(&self, item: &Item) -> Result<(), String> {
            if self.refuse_delete.as_deref() == Some(item.service.as_str()) {
                return Err("refused".into());
            }
            self.items
                .borrow_mut()
                .remove(&(item.service.clone(), item.account.clone()));
            Ok(())
        }
    }

    fn services() -> Services {
        Services {
            old_plugins: "test.old.plugins".into(),
            new_plugins: "test.new.plugins".into(),
            old_browser_passwords: "test.old.passwords".into(),
            new_browser_passwords: "test.new.passwords".into(),
            old_db: "test.old.db".into(),
            new_db: "test.new.db".into(),
            browser_storage: Some((
                Item::new("test.storage", "Old"),
                Item::new("test.storage", "New"),
            )),
        }
    }

    #[test]
    fn the_browser_storage_key_gets_its_new_account_once() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("SOCode");
        let memory = Memory::default();
        memory.put("test.storage", "Old", "key");
        assert!(migrate_keychain(&memory, &data, None, &services()));
        assert_eq!(memory.value("test.storage", "New").as_deref(), Some("key"));
        assert_eq!(memory.value("test.storage", "Old"), None);
        assert!(data.join(KEYCHAIN_BROWSER_STORAGE_MARKER).is_file());

        memory.put("test.storage", "Old", "again");
        assert!(!migrate_keychain(&memory, &data, None, &services()));
        assert_eq!(memory.value("test.storage", "New").as_deref(), Some("key"));
    }

    #[test]
    fn without_a_browser_storage_item_nothing_is_asked_for() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("SOCode Development");
        let memory = Memory::default();
        memory.put("test.storage", "Old", "key");
        let services = Services {
            browser_storage: None,
            ..services()
        };
        migrate_keychain(&memory, &data, None, &services);
        assert_eq!(memory.value("test.storage", "Old").as_deref(), Some("key"));
        assert!(!data.join(KEYCHAIN_BROWSER_STORAGE_MARKER).exists());
    }

    #[test]
    fn data_source_passwords_move_once_even_after_the_first_migration() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("SOCode");
        let db = data.join("db");
        std::fs::create_dir_all(&db).unwrap();
        let mut first = crate::db::source::DataSource::new("prod");
        first.id = "source-1".into();
        let mut second = crate::db::source::DataSource::new("stage");
        second.id = "source-2".into();
        crate::db::source::DataSourceStore::new(&db)
            .save(&[first, second])
            .unwrap();
        // The plugin and browser step ran before the data source step existed.
        std::fs::write(data.join(KEYCHAIN_MARKER), "").unwrap();

        let memory = Memory::default();
        memory.put("test.old.db", "passwords", r#"{"source-1":"a"}"#);
        memory.put("test.old.db", "source-2", "b");
        memory.put("test.old.db", "integration:monday", "token");
        memory.put("test.old.db", "unlisted", "kept");
        // Already in the new service with another value: both stay.
        memory.put("test.new.db", "integration:monday", "newer");

        assert!(migrate_keychain(&memory, &data, None, &services()));
        assert_eq!(
            memory.value("test.new.db", "passwords").as_deref(),
            Some(r#"{"source-1":"a"}"#)
        );
        assert_eq!(memory.value("test.old.db", "passwords"), None);
        assert_eq!(
            memory.value("test.new.db", "source-2").as_deref(),
            Some("b")
        );
        assert_eq!(memory.value("test.old.db", "source-2"), None);
        assert_eq!(
            memory.value("test.old.db", "integration:monday").as_deref(),
            Some("token")
        );
        assert_eq!(
            memory.value("test.new.db", "integration:monday").as_deref(),
            Some("newer")
        );
        assert_eq!(
            memory.value("test.old.db", "unlisted").as_deref(),
            Some("kept")
        );
        let log = std::fs::read_to_string(data.join(KEYCHAIN_DB_MARKER)).unwrap();
        assert!(log.contains("test.old.db\tsource-2\tMoved"), "{log}");
        assert!(log.contains("Conflict"), "{log}");

        memory.put("test.old.db", "source-1", "again");
        assert!(!migrate_keychain(&memory, &data, None, &services()));
        assert_eq!(
            memory.value("test.old.db", "source-1").as_deref(),
            Some("again")
        );
    }

    #[test]
    fn a_refused_data_source_password_stays_in_the_old_service() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("SOCode Development");
        let memory = Memory {
            refuse_write: Some("test.new.db".into()),
            ..Default::default()
        };
        memory.put("test.old.db", "passwords", "{}");
        assert!(migrate_keychain(&memory, &data, None, &services()));
        assert_eq!(
            memory.value("test.old.db", "passwords").as_deref(),
            Some("{}")
        );
        assert_eq!(memory.value("test.new.db", "passwords"), None);
        assert!(data.join(KEYCHAIN_DB_MARKER).is_file());
    }

    /// Every file under `root`, relative, with its contents.
    fn snapshot(root: &Path) -> Vec<(String, Vec<u8>)> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                if path.is_dir() {
                    out.push((format!("{relative}/"), Vec::new()));
                    walk(root, &path, out);
                } else {
                    out.push((relative, std::fs::read(&path).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out.sort();
        out
    }

    #[test]
    fn development_items_are_copied_once_without_replacing_anything() {
        let root = tempfile::tempdir().unwrap();
        let development = root.path().join("SOCode Development");
        let installed = root.path().join("SOCode");
        let write = |path: PathBuf, body: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        write(development.join("db/datasources.json"), "[sources]");
        write(development.join("db/consoles/a.sql"), "select 1");
        write(development.join("backgrounds/dev.png"), "dev png");
        write(development.join("backgrounds/same.png"), "dev same");
        write(development.join("prompt-history.json"), "[prompts]");
        write(
            development.join("integrations/monday/writeback.json"),
            "ledger",
        );
        // Development data that is not one of the items.
        write(development.join("monocode.db"), "dev database");
        write(development.join("integrations/monday/boards.json"), "cache");
        write(installed.join("backgrounds/release.png"), "release png");
        write(installed.join("backgrounds/same.png"), "release same");
        write(installed.join("monocode.db"), "release database");
        let before = snapshot(&development);

        let outcome = copy_development_items(&development, &installed, DEVELOPMENT_ITEMS).unwrap();
        assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
        assert_eq!(outcome.skipped, vec!["backgrounds/same.png".to_owned()]);
        assert_eq!(outcome.copied.len(), 5, "{:?}", outcome.copied);
        let read = |path: &str| std::fs::read_to_string(installed.join(path)).unwrap();
        assert_eq!(read("db/datasources.json"), "[sources]");
        assert_eq!(read("db/consoles/a.sql"), "select 1");
        assert_eq!(read("backgrounds/dev.png"), "dev png");
        assert_eq!(read("backgrounds/release.png"), "release png");
        assert_eq!(read("backgrounds/same.png"), "release same");
        assert_eq!(read("prompt-history.json"), "[prompts]");
        assert_eq!(read("integrations/monday/writeback.json"), "ledger");
        assert_eq!(read("monocode.db"), "release database");
        assert!(!installed.join("integrations/monday/boards.json").exists());
        assert!(!installed.join("sounds").exists());
        let log = read(DEVELOPMENT_ITEMS_MARKER);
        assert!(
            log.contains("Copied 5 files, kept 1 existing files, 0 failed."),
            "{log}"
        );
        // No temporary files left behind.
        assert!(snapshot(&installed)
            .iter()
            .all(|(path, _)| !path.contains(".socode-copy")));
        // The development folder is untouched.
        assert_eq!(snapshot(&development), before);

        // The marker stops a second run.
        write(development.join("sounds/finished.wav"), "wav");
        std::fs::remove_file(installed.join("prompt-history.json")).unwrap();
        assert_eq!(
            copy_development_items(&development, &installed, DEVELOPMENT_ITEMS),
            None
        );
        assert!(!installed.join("sounds").exists());
        assert!(!installed.join("prompt-history.json").exists());
    }

    #[test]
    fn without_a_development_folder_only_the_marker_is_written() {
        let root = tempfile::tempdir().unwrap();
        let development = root.path().join("SOCode Development");
        let installed = root.path().join("SOCode");
        let outcome = copy_development_items(&development, &installed, DEVELOPMENT_ITEMS).unwrap();
        assert_eq!(outcome, ItemsCopy::default());
        assert!(installed.join(DEVELOPMENT_ITEMS_MARKER).is_file());
        assert!(!development.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_file_does_not_stop_the_others() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let development = root.path().join("SOCode Development");
        let installed = root.path().join("SOCode");
        std::fs::create_dir_all(development.join("db")).unwrap();
        std::fs::write(development.join("db/secret.json"), "x").unwrap();
        std::fs::write(development.join("prompt-history.json"), "[]").unwrap();
        let unreadable = development.join("db/secret.json");
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&unreadable).is_ok() {
            // Running as root: permissions do not apply.
            return;
        }
        let outcome = copy_development_items(&development, &installed, DEVELOPMENT_ITEMS).unwrap();
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(outcome.failed.len(), 1, "{outcome:?}");
        assert_eq!(outcome.failed[0].0, "db/secret.json");
        assert_eq!(outcome.copied, vec!["prompt-history.json".to_owned()]);
        assert!(!installed.join("db/secret.json").exists());
        assert!(installed.join(DEVELOPMENT_ITEMS_MARKER).is_file());
        assert_eq!(std::fs::read_to_string(&unreadable).unwrap(), "x");
    }

    #[test]
    fn a_folder_moves_once_and_never_over_a_newer_one() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("com.monocode.desktop");
        let new = root.path().join("SOCode");
        assert_eq!(move_dir(&old, &new), DirMove::Fresh);

        std::fs::create_dir_all(old.join("Browser")).unwrap();
        std::fs::write(old.join("monocode.db"), "db").unwrap();
        assert_eq!(move_dir(&old, &new), DirMove::Moved);
        assert!(!old.exists());
        assert_eq!(
            std::fs::read_to_string(new.join("monocode.db")).unwrap(),
            "db"
        );
        assert!(new.join("Browser").is_dir());
        // Idempotent.
        assert_eq!(move_dir(&old, &new), DirMove::Kept { old_left: false });

        // Both exist: the new one wins, the old one is untouched.
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("monocode.db"), "older").unwrap();
        assert_eq!(move_dir(&old, &new), DirMove::Kept { old_left: true });
        assert_eq!(
            std::fs::read_to_string(old.join("monocode.db")).unwrap(),
            "older"
        );
        assert_eq!(
            std::fs::read_to_string(new.join("monocode.db")).unwrap(),
            "db"
        );
    }

    #[test]
    fn a_file_in_the_old_place_is_not_moved() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("Monocode Development");
        std::fs::write(&old, "not a folder").unwrap();
        let new = root.path().join("SOCode Development");
        assert_eq!(move_dir(&old, &new), DirMove::Fresh);
        assert!(old.is_file());
        assert!(!new.exists());
    }

    #[test]
    fn an_item_is_deleted_only_after_the_new_one_holds_it() {
        let old = Item::new("old", "a");
        let new = Item::new("new", "a");

        let memory = Memory::default();
        assert_eq!(move_item(&memory, &old, &new), ItemMove::Absent);
        memory.put("old", "a", "secret");
        assert_eq!(move_item(&memory, &old, &new), ItemMove::Moved);
        assert_eq!(memory.value("new", "a").as_deref(), Some("secret"));
        assert_eq!(memory.value("old", "a"), None);

        // Same value already there: the old copy goes.
        memory.put("old", "a", "secret");
        assert_eq!(move_item(&memory, &old, &new), ItemMove::AlreadyMoved);
        assert_eq!(memory.value("old", "a"), None);

        // Another value there: both stay.
        memory.put("old", "a", "other");
        assert_eq!(move_item(&memory, &old, &new), ItemMove::Conflict);
        assert_eq!(memory.value("old", "a").as_deref(), Some("other"));
        assert_eq!(memory.value("new", "a").as_deref(), Some("secret"));

        // A refused read, write or delete keeps the old item.
        for refuse in ["read", "write", "delete"] {
            let memory = Memory {
                refuse_read: (refuse == "read").then(|| "old".into()),
                refuse_write: (refuse == "write").then(|| "new".into()),
                refuse_delete: (refuse == "delete").then(|| "old".into()),
                ..Default::default()
            };
            memory.put("old", "a", "secret");
            let outcome = move_item(&memory, &old, &new);
            assert!(
                matches!(&outcome, ItemMove::Failed { copied, .. } if *copied == (refuse == "delete")),
                "{refuse}: {outcome:?}"
            );
            assert_eq!(memory.value("old", "a").as_deref(), Some("secret"));
        }
    }

    #[test]
    fn a_data_folder_moves_its_vault_key_and_plugin_secrets_once() {
        use crate::browser::passwords::keychain::account_for;
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("com.monocode.desktop");
        let data = root.path().join("SOCode");
        let plugin = data.join("Plugin Data/acme.launchpad");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("secrets.json"), r#"["token","refresh"]"#).unwrap();
        std::fs::create_dir_all(data.join("Plugin Data/local.no-secrets")).unwrap();

        let memory = Memory::default();
        let services = services();
        let old_account = account_for(Some(&legacy));
        let new_account = account_for(Some(&data));
        memory.put("test.old.passwords", &old_account, "vault key");
        memory.put("test.old.plugins", "acme.launchpad/token", "t");
        memory.put("test.old.plugins", "acme.launchpad/refresh", "r");
        memory.put("test.old.plugins", "someone.else/token", "untouched");

        assert!(migrate_keychain(&memory, &data, Some(&legacy), &services));
        assert_eq!(
            memory.value("test.new.passwords", &new_account).as_deref(),
            Some("vault key")
        );
        assert_eq!(memory.value("test.old.passwords", &old_account), None);
        assert_eq!(
            memory
                .value("test.new.plugins", "acme.launchpad/token")
                .as_deref(),
            Some("t")
        );
        assert_eq!(
            memory
                .value("test.new.plugins", "acme.launchpad/refresh")
                .as_deref(),
            Some("r")
        );
        assert_eq!(
            memory.value("test.old.plugins", "acme.launchpad/token"),
            None
        );
        // Not listed by this folder's plugins: left alone.
        assert_eq!(
            memory
                .value("test.old.plugins", "someone.else/token")
                .as_deref(),
            Some("untouched")
        );
        assert!(data.join(KEYCHAIN_MARKER).is_file());

        // The marker stops a second run, so a refused prompt is not repeated.
        memory.put("test.old.plugins", "acme.launchpad/token", "again");
        assert!(!migrate_keychain(&memory, &data, Some(&legacy), &services));
        assert_eq!(
            memory
                .value("test.old.plugins", "acme.launchpad/token")
                .as_deref(),
            Some("again")
        );
    }

    #[test]
    fn a_refused_read_is_tried_once_and_loses_nothing() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("SOCode Development");
        let plugin = data.join("Plugin Data/local.p");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("secrets.json"), r#"["k"]"#).unwrap();
        let memory = Memory {
            refuse_read: Some("test.old.plugins".into()),
            ..Default::default()
        };
        memory.put("test.old.plugins", "local.p/k", "v");
        assert!(migrate_keychain(&memory, &data, None, &services()));
        assert_eq!(
            memory.value("test.old.plugins", "local.p/k").as_deref(),
            Some("v")
        );
        assert_eq!(memory.value("test.new.plugins", "local.p/k"), None);
        assert!(!migrate_keychain(&memory, &data, None, &services()));
    }

    #[test]
    fn the_os_store_moves_items_between_services() {
        // Test builds keep credentials in memory (crate::credentials).
        let old = Item::new("dev.socode.test.app-dirs.old", "account");
        let new = Item::new("dev.socode.test.app-dirs.new", "account");
        OsSecrets.set(&old, "value").unwrap();
        assert_eq!(move_item(&OsSecrets, &old, &new), ItemMove::Moved);
        assert_eq!(OsSecrets.get(&new).unwrap().as_deref(), Some("value"));
        assert_eq!(OsSecrets.get(&old).unwrap(), None);
        OsSecrets.delete(&new).unwrap();
    }

    #[test]
    fn folder_names() {
        assert!(installed_data_dir().ends_with("SOCode"));
        assert!(legacy_installed_data_dir().ends_with("com.monocode.desktop"));
        assert!(development_data_dir().ends_with("SOCode Development"));
        assert!(legacy_development_data_dir().ends_with("Monocode Development"));
    }
}

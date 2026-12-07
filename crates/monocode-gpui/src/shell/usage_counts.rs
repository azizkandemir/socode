//! Anonymous usage counts (`monocode_core::telemetry`): the
//! Privacy setting's choice reaches the data folder, and the heartbeat runs
//! while it is on.
use super::*;

impl Shell {
    /// Mirrors "Share anonymous usage counts" into the data folder, where the
    /// update check and the heartbeat read it, and starts the heartbeat once
    /// (it does nothing for runs that are not counted, such as debug builds).
    pub(super) fn apply_usage_counts(&self) {
        let Some(folder) = locked(&self.store)
            .ok()
            .and_then(|store| store.data_dir().map(std::path::Path::to_path_buf))
        else {
            return;
        };
        let on = self.workspace.preferences.share_usage_counts;
        if let Err(error) = monocode_core::telemetry::set_sharing(&folder, on) {
            eprintln!("Cannot keep the usage counts setting: {error}");
        }
        monocode_core::telemetry::start_heartbeat(folder);
    }
}

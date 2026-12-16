//! Provider setup reads the host's committed Desktop settings. The host owns
//! writes to the selected routes. The panel owns the staged Keychain entries
//! and may retire an old key only after a durable, matching receipt.
use freely_llm::macos_keychain::KeychainInteraction;
use freely_storage::{DesktopSettings, DesktopSettingsStore, PreferencesError};
use std::sync::{Arc, OnceLock};

/// Keychain UI policy is process-wide. Use the same interaction state for
/// every editor and worker so a late operation cannot prompt during Hide.
pub(crate) fn silent_keychain() -> Option<Arc<KeychainInteraction>> {
    static UI: OnceLock<Arc<KeychainInteraction>> = OnceLock::new();
    let interaction = UI.get_or_init(Arc::default);
    interaction
        .set_suppressed(true)
        .ok()?
        .then(|| interaction.clone())
}

fn store() -> Result<DesktopSettingsStore, PreferencesError> {
    DesktopSettingsStore::default_directory().map(DesktopSettingsStore::new)
}

pub(crate) fn read() -> Result<DesktopSettings, PreferencesError> {
    store()?.read_existing()
}

/// Recheck the reviewed recipient before a probe can access a saved key or
/// send a billable request. The host checks it again under the write lock.
pub(crate) fn answers_unchanged(
    expected: &freely_mac_host::protocol::AnswerRouteSelection,
) -> bool {
    read().is_ok_and(|settings| {
        freely_mac_host::protocol::AnswerRouteSelection::from_settings(&settings) == *expected
    })
}

/// A writer may have reselected a key since the host saved its replacement.
/// Keep the lock until the scoped deletion finishes. Fail closed on contention.
pub(crate) fn with_current_routes(retire: impl FnOnce(DesktopSettings) -> bool) -> bool {
    store().is_ok_and(|store| with_locked_routes(&store, retire))
}

fn with_locked_routes(
    store: &DesktopSettingsStore,
    retire: impl FnOnce(DesktopSettings) -> bool,
) -> bool {
    let Ok(_writer) = store.open_writer() else {
        return false;
    };
    store.read_existing().is_ok_and(retire)
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::{ApiAnswerProvider, ApiAnswerSettings};

    #[test]
    fn retirement_rechecks_current_routes_while_excluding_other_writers() {
        let profile = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(profile.path());
        let selected = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
        let mut settings = DesktopSettings::default();
        settings.select_api_answer(Some(selected.clone())).unwrap();
        let mut writer = store.open_writer().unwrap();
        writer.save(&settings).unwrap();
        assert!(!with_locked_routes(&store, |_| panic!(
            "another writer holds the lock"
        )));
        drop(writer);
        assert!(with_locked_routes(&store, |current| {
            assert!(matches!(
                store.open_writer(),
                Err(PreferencesError::SettingsInUse)
            ));
            current.api_answer == Some(selected)
        }));
        assert!(store.open_writer().is_ok());
    }
}

mod appearance;
mod connections;
mod meeting;

use super::*;
use freely_mac_host::protocol::{MeetingMicrophone, MeetingPreparation, MeetingSystemAudio};
use freely_storage::{ApiAnswerProvider, ApiAnswerSettings, InterfaceLanguage};

fn fixture_store() -> (tempfile::TempDir, DesktopSettingsStore) {
    let directory = tempfile::tempdir().unwrap();
    let store = DesktopSettingsStore::new(directory.path());
    (directory, store)
}

use super::*;

pub(super) fn fixture_host() -> (Host, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let events = EventSender {
        events: mpsc::channel().0,
        wake: RunLoopWake::install().unwrap(),
    };
    let host = Host::new(
        directory.path().to_owned(),
        directory.path().to_owned(),
        events.clone(),
        Hotkeys::new(&[], false, events),
        ShellState::load(directory.path().join("Shell")).unwrap(),
        Some(DesktopSettingsStore::new(directory.path())),
    );
    (host, directory)
}

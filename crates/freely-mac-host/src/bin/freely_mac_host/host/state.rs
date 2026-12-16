//! Host-only settings survive panel retirement. The host lease serializes writes.
use freely_mac_host::local::make_private_directory;
pub(super) use freely_storage::DisplayShareMode as DisplayShare;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
struct Values {
    hotkeys_enabled: bool,
    // Only 1.0 profiles without a separate toggle choice inherit the
    // optional keyboard tap preference. An explicit false always wins.
    #[cfg(feature = "desktop-release")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    toggle_enabled: Option<bool>,
    display_share: DisplayShare,
}

pub struct ShellState {
    directory: PathBuf,
    values: Values,
}

impl ShellState {
    pub fn load(directory: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(
            directory
                .parent()
                .expect("shell state directory has a parent"),
        )?;
        make_private_directory(&directory)?;
        let values = read_values(&directory.join("shell-state.json"))?;
        Ok(Self { directory, values })
    }

    pub fn hotkeys_enabled(&self) -> bool {
        self.values.hotkeys_enabled
    }

    #[cfg(feature = "desktop-release")]
    pub fn toggle_enabled(&self) -> bool {
        self.values
            .toggle_enabled
            .unwrap_or(self.values.hotkeys_enabled)
    }

    pub fn display_share(&self) -> DisplayShare {
        self.values.display_share
    }

    pub fn set_hotkeys_enabled(&mut self, hotkeys_enabled: bool) -> io::Result<()> {
        self.save(Values {
            hotkeys_enabled,
            #[cfg(feature = "desktop-release")]
            toggle_enabled: Some(hotkeys_enabled),
            ..self.values
        })
    }

    pub fn set_display_share(&mut self, display_share: DisplayShare) -> io::Result<()> {
        self.save(Values {
            display_share,
            ..self.values
        })
    }

    fn save(&mut self, values: Values) -> io::Result<()> {
        if values == self.values {
            return Ok(());
        }
        let path = self.directory.join("shell-state.json");
        let staging = self.directory.join("shell-state.tmp");
        // Discard an abandoned staging entry by name. Truncating it could
        // modify another file if the entry was a hard link.
        match fs::remove_file(&staging) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&staging)?;
        file.write_all(&serde_json::to_vec(&values)?)?;
        file.sync_all()?;
        fs::rename(staging, path)?;
        self.values = values;
        Ok(())
    }
}

fn read_values(path: &Path) -> io::Result<Values> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Values {
                #[cfg(feature = "desktop-release")]
                toggle_enabled: Some(true),
                ..Values::default()
            });
        }
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || metadata.len() > 1024 {
        return Err(io::Error::other("Invalid Freely shell state"));
    }
    let file: File = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    // A malformed state fails closed instead of clearing the display-share lock.
    Ok(serde_json::from_reader(file.take(1025))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "desktop-release")]
    #[test]
    fn clean_desktop_starts_with_only_the_toggle_and_persists_an_explicit_opt_out() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("Shell");
        let mut shell = ShellState::load(directory.clone()).unwrap();
        assert!(shell.toggle_enabled());
        assert!(!shell.hotkeys_enabled());
        shell.set_hotkeys_enabled(false).unwrap();
        let mut disabled = ShellState::load(directory.clone()).unwrap();
        assert!(!disabled.toggle_enabled());
        disabled.set_hotkeys_enabled(true).unwrap();
        let enabled = ShellState::load(directory).unwrap();
        assert!(enabled.toggle_enabled() && enabled.hotkeys_enabled());
    }

    #[cfg(feature = "desktop-release")]
    #[test]
    fn explicit_toggle_opt_out_overrides_enabled_extra_shortcuts() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("Shell");
        make_private_directory(&directory).unwrap();
        fs::write(
            directory.join("shell-state.json"),
            br#"{"hotkeys_enabled":true,"toggle_enabled":false,"display_share":"inactive"}"#,
        )
        .unwrap();
        let shell = ShellState::load(directory).unwrap();
        assert!(shell.hotkeys_enabled());
        assert!(!shell.toggle_enabled());
    }

    #[cfg(feature = "desktop-release")]
    #[test]
    fn respects_explicit_shortcut_choices_saved_by_older_versions() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("Shell");
        make_private_directory(&directory).unwrap();
        for enabled in [false, true] {
            fs::write(
                directory.join("shell-state.json"),
                format!(r#"{{"hotkeys_enabled":{enabled},"display_share":"inactive"}}"#),
            )
            .unwrap();
            let shell = ShellState::load(directory.clone()).unwrap();
            assert_eq!(shell.hotkeys_enabled(), enabled);
            assert_eq!(shell.toggle_enabled(), enabled);
        }
    }

    #[test]
    fn existing_awaiting_show_state_stays_hidden_across_shortcut_edits() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("Shell");
        make_private_directory(&directory).unwrap();
        let path = directory.join("shell-state.json");
        fs::write(
            &path,
            br#"{"hotkeys_enabled":true,"display_share":"awaiting_show"}"#,
        )
        .unwrap();
        let mut shell = ShellState::load(directory.clone()).unwrap();
        shell.set_hotkeys_enabled(false).unwrap();
        let loaded = ShellState::load(directory).unwrap();
        assert!(!loaded.hotkeys_enabled());
        assert_eq!(loaded.display_share(), DisplayShare::AwaitingShow);
    }

    #[test]
    fn a_stale_staging_name_cannot_overwrite_another_file() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("Shell");
        let mut shell = ShellState::load(directory.clone()).unwrap();
        let existing = root.path().join("existing");
        fs::write(&existing, b"unchanged").unwrap();
        fs::hard_link(&existing, directory.join("shell-state.tmp")).unwrap();
        shell.set_display_share(DisplayShare::Active).unwrap();
        assert_eq!(fs::read(existing).unwrap(), b"unchanged");
        assert_eq!(
            ShellState::load(directory).unwrap().display_share(),
            DisplayShare::Active
        );
    }

    #[test]
    fn a_failed_save_preserves_the_display_lock_in_memory_and_on_disk() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("Shell");
        let mut shell = ShellState::load(directory.clone()).unwrap();
        shell.set_display_share(DisplayShare::Active).unwrap();
        fs::create_dir(directory.join("shell-state.tmp")).unwrap();
        assert!(shell.set_display_share(DisplayShare::AwaitingShow).is_err());
        assert_eq!(shell.display_share(), DisplayShare::Active);
        assert_eq!(
            ShellState::load(directory).unwrap().display_share(),
            DisplayShare::Active
        );
    }
}

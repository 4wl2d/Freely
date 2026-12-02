use anyhow::{ensure, Context as _, Result};
use freely_storage::{
    clear_desktop_files, validate_desktop_cleanup_files, validate_desktop_cleanup_root,
    DesktopSettingsStore, DisplayShareStore, PreferencesError,
};
use std::ffi::OsString;

pub(super) fn run(extra: Option<OsString>) -> Result<()> {
    ensure!(extra.is_none(), "--clear-desktop-data takes no arguments");
    let directory = DesktopSettingsStore::default_directory()?;
    validate_desktop_cleanup_root(&directory)?;
    let _owner = match DisplayShareStore::acquire_owner_lock(&directory) {
        Err(PreferencesError::SettingsInUse) => {
            anyhow::bail!(
                "Freely is running. End the meeting and exit Freely before clearing its data."
            )
        }
        result => result?,
    };
    validate_desktop_cleanup_files(&directory)?;
    super::session::grok_workspace::ensure_data_cleanup_safe(&directory)
        .context("Could not confirm that the previous Grok Build meeting stopped")?;

    freely_llm::windows_credman::delete_desktop_credentials()
        .context("Deleting Freely Desktop credentials")?;
    clear_desktop_files(&directory)?;
    println!("Freely Desktop data was cleared.");
    Ok(())
}

use anyhow::{ensure, Context as _, Result};
use freely_storage::{
    clear_desktop_files_excluding_grok_runs, validate_desktop_cleanup_files_excluding_grok_runs,
    validate_desktop_cleanup_root, DesktopSettingsStore, DisplayShareStore, PreferencesError,
};
use std::ffi::OsString;

use super::session::grok_workspace::GrokDataCleanup;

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
    let mut grok = GrokDataCleanup::prepare(&directory)
        .context("Could not confirm that the previous Grok Build meeting stopped")?;
    validate_desktop_cleanup_files_excluding_grok_runs(&directory, grok.excluded())?;
    grok.reclaim_retired()
        .context("Could not remove the previous Grok Build meeting files")?;

    freely_llm::windows_credman::delete_desktop_credentials()
        .context("Deleting Freely Desktop credentials")?;
    clear_desktop_files_excluding_grok_runs(&directory, grok.excluded())?;
    println!("Freely Desktop data was cleared.");
    Ok(())
}

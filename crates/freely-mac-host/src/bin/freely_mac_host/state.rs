use freely_mac_host::local::make_private_directory;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayShare {
    #[default]
    Inactive,
    Active,
    AwaitingShow,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
struct Values {
    hotkeys_enabled: bool,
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

    pub fn display_share(&self) -> DisplayShare {
        self.values.display_share
    }

    pub fn set_hotkeys_enabled(&mut self, hotkeys_enabled: bool) -> io::Result<()> {
        self.save(Values {
            hotkeys_enabled,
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
        // The host lock serializes writers, including process restarts.
        let path = self.directory.join("shell-state.json");
        let staging = self.directory.join("shell-state.tmp");
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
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
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Values::default()),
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

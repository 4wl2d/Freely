use super::{Entry, EntryKind};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::macos::fs::MetadataExt;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path};

const DIRECTORY_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Identity {
    device: u64,
    inode: u64,
    birth_time: (i64, i64),
}

impl Identity {
    fn matches(&self, metadata: &Metadata) -> bool {
        self.device == metadata.st_dev()
            && self.inode == metadata.st_ino()
            && self.birth_time == (metadata.st_birthtime(), metadata.st_birthtime_nsec())
    }
}

pub(super) struct Root(File);

impl Root {
    pub(super) fn open(freely: &Path) -> io::Result<Option<Self>> {
        // The application data prefix can include a system alias. Anchor
        // Freely itself and open every component below it without following links.
        let Some(freely) = optional(
            OpenOptions::new()
                .read(true)
                .custom_flags(DIRECTORY_FLAGS)
                .open(freely),
        )?
        else {
            return Ok(None);
        };
        Ok(optional(open_child(&freely, c"Desktop", DIRECTORY_FLAGS))?.map(Self))
    }

    fn directory(&self, relative: &Path) -> io::Result<Option<File>> {
        // Open a fresh cursor for fdopendir even when listing the root.
        let mut current = open_child(&self.0, c".", DIRECTORY_FLAGS)?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(invalid_entry());
            };
            let Some(child) = optional(open_child(&current, &c_name(name)?, DIRECTORY_FLAGS))?
            else {
                return Ok(None);
            };
            current = child;
        }
        Ok(Some(current))
    }

    fn parent(&self, relative: &Path) -> io::Result<Option<(File, CString)>> {
        let name = c_name(relative.file_name().ok_or_else(invalid_entry)?)?;
        let parent = relative.parent().ok_or_else(invalid_entry)?;
        Ok(self.directory(parent)?.map(|directory| (directory, name)))
    }

    pub(super) fn metadata(&self, relative: &Path) -> io::Result<Option<Entry>> {
        let Some((parent, name)) = self.parent(relative)? else {
            return Ok(None);
        };
        entry(&parent, &name)
    }

    pub(super) fn read_names(&self, relative: &Path) -> io::Result<Vec<OsString>> {
        let Some(directory) = self.directory(relative)? else {
            return Ok(Vec::new());
        };
        let stream = unsafe { libc::fdopendir(directory.as_raw_fd()) };
        if stream.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _ = directory.into_raw_fd();
        let stream = DirectoryStream(stream);
        let mut names = Vec::new();
        loop {
            let item = unsafe {
                *libc::__error() = 0;
                libc::readdir(stream.0)
            };
            if item.is_null() {
                let error = unsafe { *libc::__error() };
                return if error == 0 {
                    Ok(names)
                } else {
                    Err(io::Error::from_raw_os_error(error))
                };
            }
            let name = unsafe { CStr::from_ptr((*item).d_name.as_ptr()) };
            if name != c"." && name != c".." {
                names.push(OsString::from_vec(name.to_bytes().to_vec()));
            }
        }
    }

    pub(super) fn open_file(&self, relative: &Path, expected: Entry) -> io::Result<File> {
        let (parent, name) = self.parent(relative)?.ok_or(io::ErrorKind::NotFound)?;
        let file = open_child(
            &parent,
            &name,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || !expected.identity.matches(&metadata) {
            return Err(invalid_entry());
        }
        Ok(file)
    }

    pub(super) fn remove(&self, relative: &Path, expected: Entry) -> io::Result<()> {
        let Some((parent, name)) = self.parent(relative)? else {
            return Ok(());
        };
        remove_child(&parent, &name, expected)
    }
}

fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| invalid_entry())
}

fn entry(parent: &File, name: &CStr) -> io::Result<Option<Entry>> {
    let mut metadata = MaybeUninit::<libc::stat>::uninit();
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            metadata.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return optional(Err(io::Error::last_os_error()));
    }
    let metadata = unsafe { metadata.assume_init() };
    let kind = match metadata.st_mode & libc::S_IFMT {
        libc::S_IFREG => EntryKind::File,
        libc::S_IFDIR => EntryKind::Directory,
        _ => return Err(invalid_entry()),
    };
    Ok(Some(Entry {
        kind,
        len: u64::try_from(metadata.st_size).map_err(|_| invalid_entry())?,
        identity: Identity {
            device: metadata.st_dev as u64,
            inode: metadata.st_ino,
            birth_time: (metadata.st_birthtime, metadata.st_birthtime_nsec),
        },
    }))
}

fn remove_child(parent: &File, name: &CStr, expected: Entry) -> io::Result<()> {
    let Some(actual) = entry(parent, name)? else {
        return Ok(());
    };
    if actual.kind != expected.kind || actual.identity != expected.identity {
        return Ok(());
    }
    let flags = match expected.kind {
        EntryKind::File => 0,
        EntryKind::Directory => libc::AT_REMOVEDIR,
    };
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn open_child(parent: &File, name: &CStr, flags: libc::c_int) -> io::Result<File> {
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn invalid_entry() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

struct DirectoryStream(*mut libc::DIR);

impl Drop for DirectoryStream {
    fn drop(&mut self) {
        unsafe { libc::closedir(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use uuid::Uuid;

    #[test]
    fn unlink_uses_the_open_parent_after_an_intermediate_alias_is_inserted() {
        let directory = tempfile::tempdir().unwrap();
        let freely = directory.path().join("Freely");
        let desktop = freely.join("Desktop");
        let legacy = Path::new("GrokRuns")
            .join(Uuid::new_v4().to_string())
            .join("work");
        let managed = desktop
            .join("GrokRuns")
            .join(crate::MAC_GROK_MANAGED_WORKSPACES_DIRECTORY)
            .join(Uuid::new_v4().to_string())
            .join("work");
        fs::create_dir_all(desktop.join(&legacy)).unwrap();
        fs::create_dir_all(&managed).unwrap();
        fs::write(desktop.join(&legacy).join("cache.json"), b"legacy").unwrap();
        fs::write(managed.join("cache.json"), b"managed").unwrap();
        let root = Root::open(&freely).unwrap().unwrap();
        let relative = legacy.join("cache.json");
        let (parent, name) = root.parent(&relative).unwrap().unwrap();
        let expected = entry(&parent, &name).unwrap().unwrap();

        let moved = desktop.join(&legacy).with_file_name("original");
        fs::rename(desktop.join(&legacy), &moved).unwrap();
        symlink(&managed, desktop.join(&legacy)).unwrap();

        assert!(root.read_names(&legacy).is_err());
        assert!(root.remove(&relative, expected).is_err());
        remove_child(&parent, &name, expected).unwrap();
        assert!(!moved.join("cache.json").exists());
        assert_eq!(fs::read(managed.join("cache.json")).unwrap(), b"managed");
    }
}

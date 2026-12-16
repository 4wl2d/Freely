use super::invalid_workspace;
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use windows::core::PWSTR;
use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows::Wdk::Storage::FileSystem::{
    FileNamesInformation, NtCreateFile, NtOpenFile, NtQueryDirectoryFile, FILE_CREATE,
    FILE_DIRECTORY_FILE, FILE_NAMES_INFORMATION, FILE_NON_DIRECTORY_FILE, FILE_OPEN_IF,
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NTCREATEFILE_CREATE_DISPOSITION,
    NTCREATEFILE_CREATE_OPTIONS,
};
use windows::Win32::Foundation::{
    RtlNtStatusToDosError, GENERIC_READ, GENERIC_WRITE, HANDLE, NTSTATUS, OBJ_CASE_INSENSITIVE,
    OBJ_DONT_REPARSE, STATUS_NO_MORE_FILES, STATUS_NO_SUCH_FILE, STATUS_SUCCESS, UNICODE_STRING,
};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ACCESS_RIGHTS, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;

const PIN_SHARE: FILE_SHARE_MODE = FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0);
const DIRECTORY_ACCESS: FILE_ACCESS_RIGHTS =
    FILE_ACCESS_RIGHTS(FILE_READ_ATTRIBUTES.0 | FILE_LIST_DIRECTORY.0);

pub(super) struct Directory(File);

impl Directory {
    /// This is used only on the trusted drive or share root. Open every
    /// pathname component below it via its parent's retained directory handle.
    pub(super) fn open_anchor(path: &Path) -> io::Result<Self> {
        Self::from_file(
            OpenOptions::new()
                .access_mode(DIRECTORY_ACCESS.0)
                .share_mode(PIN_SHARE.0)
                .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
                .open(path)?,
        )
    }

    pub(super) fn from_file(file: File) -> io::Result<Self> {
        if !ordinary_metadata(&file)?.is_dir() {
            return Err(invalid_workspace());
        }
        Ok(Self(file))
    }

    pub(super) fn file(&self) -> &File {
        &self.0
    }

    pub(super) fn open_directory(&self, name: &OsStr, deleting: bool) -> io::Result<Self> {
        let access = if deleting {
            DIRECTORY_ACCESS | DELETE
        } else {
            DIRECTORY_ACCESS
        };
        Self::from_file(self.open(name, access, PIN_SHARE, FILE_DIRECTORY_FILE, None)?)
    }

    pub(super) fn create_directory(&self, name: &OsStr, allow_existing: bool) -> io::Result<Self> {
        let disposition = if allow_existing {
            FILE_OPEN_IF
        } else {
            FILE_CREATE
        };
        Self::from_file(self.open(
            name,
            DIRECTORY_ACCESS,
            PIN_SHARE,
            FILE_DIRECTORY_FILE,
            Some(disposition),
        )?)
    }

    pub(super) fn open_receipt(&self, name: &OsStr, create: bool) -> io::Result<File> {
        let access = FILE_ACCESS_RIGHTS(GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0);
        self.open(
            name,
            access,
            FILE_SHARE_MODE(0),
            FILE_NON_DIRECTORY_FILE,
            create.then_some(FILE_CREATE),
        )
    }

    pub(super) fn open_for_deletion(&self, name: &OsStr) -> io::Result<File> {
        self.open(
            name,
            DIRECTORY_ACCESS | DELETE,
            PIN_SHARE,
            NTCREATEFILE_CREATE_OPTIONS(0),
            None,
        )
    }

    fn open(
        &self,
        name: &OsStr,
        access: FILE_ACCESS_RIGHTS,
        share: FILE_SHARE_MODE,
        options: NTCREATEFILE_CREATE_OPTIONS,
        create: Option<NTCREATEFILE_CREATE_DISPOSITION>,
    ) -> io::Result<File> {
        let mut units: Vec<u16> = name.encode_wide().collect();
        if !is_single_name(&units) {
            return Err(invalid_workspace());
        }
        let length =
            u16::try_from(units.len() * size_of::<u16>()).map_err(|_| invalid_workspace())?;
        let name = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: PWSTR(units.as_mut_ptr()),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: HANDLE(self.0.as_raw_handle()),
            ObjectName: &name,
            Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            ..Default::default()
        };
        let mut handle = HANDLE::default();
        let mut result = IO_STATUS_BLOCK::default();
        let access = access | SYNCHRONIZE;
        let mut options = options | FILE_SYNCHRONOUS_IO_NONALERT;
        // FILE_DIRECTORY_FILE cannot be combined with FILE_OPEN_REPARSE_POINT.
        // The object attributes prohibit reparse processing for both cases.
        if options.0 & FILE_DIRECTORY_FILE.0 == 0 {
            options |= FILE_OPEN_REPARSE_POINT;
        }
        // The parent, name and status buffers stay live for this synchronous
        // operation. The kernel resolves exactly one component from the handle.
        let status = unsafe {
            if let Some(disposition) = create {
                NtCreateFile(
                    &mut handle,
                    access,
                    &attributes,
                    &mut result,
                    None,
                    FILE_ATTRIBUTE_NORMAL,
                    share,
                    disposition,
                    options,
                    None,
                    0,
                )
            } else {
                NtOpenFile(
                    &mut handle,
                    access.0,
                    &attributes,
                    &mut result,
                    share.0,
                    options.0,
                )
            }
        };
        if status != STATUS_SUCCESS {
            return Err(nt_error(status));
        }
        if handle.is_invalid() {
            return Err(invalid_workspace());
        }
        Ok(unsafe { File::from_raw_handle(handle.0) })
    }

    pub(super) fn names(&self) -> io::Result<Vec<OsString>> {
        // Directory queries require aligned memory and return exact valid bytes.
        #[repr(align(8))]
        struct Buffer([u8; 1024]);
        let mut buffer = Buffer([0; 1024]);
        let mut result = IO_STATUS_BLOCK::default();
        let mut names = Vec::new();
        let mut restart = true;
        loop {
            let status = unsafe {
                NtQueryDirectoryFile(
                    HANDLE(self.0.as_raw_handle()),
                    None,
                    None,
                    None,
                    &mut result,
                    buffer.0.as_mut_ptr().cast(),
                    buffer.0.len() as u32,
                    FileNamesInformation,
                    1,
                    None,
                    u8::from(restart),
                )
            };
            if status == STATUS_NO_MORE_FILES || (restart && status == STATUS_NO_SUCH_FILE) {
                return Ok(names);
            }
            if status != STATUS_SUCCESS {
                return Err(nt_error(status));
            }
            restart = false;
            let data = buffer
                .0
                .get(..result.Information)
                .ok_or_else(invalid_workspace)?;
            if let Some(name) = directory_name(data)? {
                names.push(name);
            }
        }
    }
}

fn directory_name(data: &[u8]) -> io::Result<Option<OsString>> {
    const NAME_LEN: usize = offset_of!(FILE_NAMES_INFORMATION, FileNameLength);
    const NAME: usize = offset_of!(FILE_NAMES_INFORMATION, FileName);
    let length = data
        .get(NAME_LEN..NAME_LEN + size_of::<u32>())
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(invalid_workspace)? as usize;
    let bytes = data
        .get(NAME..)
        .and_then(|bytes| bytes.get(..length))
        .ok_or_else(invalid_workspace)?;
    let (pairs, trailing) = bytes.as_chunks::<2>();
    if pairs.is_empty() || !trailing.is_empty() {
        return Err(invalid_workspace());
    }
    let units: Vec<_> = pairs.iter().copied().map(u16::from_le_bytes).collect();
    if units == [b'.' as u16] || units == [b'.' as u16, b'.' as u16] {
        return Ok(None);
    }
    if !is_single_name(&units) {
        return Err(invalid_workspace());
    }
    Ok(Some(OsString::from_wide(&units)))
}

fn is_single_name(name: &[u16]) -> bool {
    const PATH_SYNTAX: [u16; 4] = [0, b'/' as u16, b':' as u16, b'\\' as u16];
    !name.is_empty()
        && name != [b'.' as u16]
        && name != [b'.' as u16, b'.' as u16]
        && !name.iter().any(|unit| PATH_SYNTAX.contains(unit))
}

pub(super) fn ordinary_metadata(file: &File) -> io::Result<Metadata> {
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(invalid_workspace());
    }
    Ok(metadata)
}

fn nt_error(status: NTSTATUS) -> io::Error {
    io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name_record(name: &str) -> Vec<u8> {
        let mut record = vec![0; offset_of!(FILE_NAMES_INFORMATION, FileName)];
        let encoded: Vec<_> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let start = offset_of!(FILE_NAMES_INFORMATION, FileNameLength);
        record[start..start + 4].copy_from_slice(&(encoded.len() as u32).to_le_bytes());
        record.extend(encoded);
        record
    }

    #[test]
    fn parses_only_complete_single_component_names() {
        assert_eq!(
            directory_name(&name_record("meeting.json")).unwrap(),
            Some(OsString::from("meeting.json"))
        );
        assert_eq!(directory_name(&name_record("..")).unwrap(), None);
        assert!(directory_name(&name_record("other/meeting.json")).is_err());
        assert!(directory_name(&name_record("meeting.json")[..13]).is_err());
    }
}

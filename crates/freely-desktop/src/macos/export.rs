use freely_mac_host::local::{application_directory, DESKTOP_RELEASE};
use freely_mac_host::protocol::TranscriptExportError;
use objc2::rc::autoreleasepool;
use objc2_foundation::{NSString, NSUTF8StringEncoding, NSURL};
use std::path::Path;

pub struct ExportDestination<'a>(&'a str);

impl<'a> ExportDestination<'a> {
    pub fn new(destination: &'a str, extension: &str) -> Result<Self, TranscriptExportError> {
        let path = Path::new(destination);
        if !path.is_absolute()
            || destination.contains('\0')
            || !path
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case(extension))
        {
            return Err(TranscriptExportError::Destination);
        }
        if DESKTOP_RELEASE {
            let directory =
                application_directory().map_err(|_| TranscriptExportError::WriteFailed)?;
            if freely_storage::export_destination_is_managed(&directory, path)
                .map_err(|_| TranscriptExportError::WriteFailed)?
            {
                return Err(TranscriptExportError::ManagedDestination);
            }
        }
        Ok(Self(destination))
    }

    pub fn write_utf8(&self, text: &str) -> Result<(), TranscriptExportError> {
        autoreleasepool(|_| {
            let url = NSURL::fileURLWithPath(&NSString::from_str(self.0));
            NSString::from_str(text)
                .writeToURL_atomically_encoding_error(&url, true, NSUTF8StringEncoding)
                .map_err(|_| TranscriptExportError::WriteFailed)
        })
    }
}

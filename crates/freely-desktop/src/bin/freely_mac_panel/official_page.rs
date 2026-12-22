//! Opens the page of a provider where people get what a connection needs.
pub(crate) use freely_desktop::official_page::OfficialPage;

/// Shows the page in the default browser.
pub(crate) fn open(page: OfficialPage) {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(page.url())) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

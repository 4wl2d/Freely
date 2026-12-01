use std::fmt::Arguments;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{Mutex, OnceLock};
use windows::Win32::UI::WindowsAndMessaging::{WM_CLOSE, WM_DESTROY, WM_NCDESTROY};

static TRACE: OnceLock<Mutex<Trace>> = OnceLock::new();

struct Trace {
    file: File,
    lines: u8,
}

pub(super) enum Role {
    Owner,
    Panel,
}

pub(super) fn start_for_resident_smoke(role: Role) {
    if !std::env::var_os("GITHUB_ACTIONS").is_some_and(|value| value == "true")
        || !std::env::var_os("RUNNER_ENVIRONMENT").is_some_and(|value| value == "github-hosted")
    {
        return;
    }
    let Some(path) = std::env::var_os("FREELY_HOSTED_RESIDENT_CLOSE_TRACE").map(PathBuf::from)
    else {
        return;
    };
    if !path.is_absolute()
        || !matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
        || !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".close-trace.log"))
    {
        return;
    }
    let (path, entry) = match role {
        Role::Owner => (path.with_extension("owner.log"), "resident-owner-entered"),
        Role::Panel => (path, "resident-panel-entered"),
    };
    let Ok(file) = OpenOptions::new().write(true).create_new(true).open(path) else {
        return;
    };
    if TRACE.set(Mutex::new(Trace { file, lines: 0 })).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(location) = info.location() {
            let basename = Path::new(location.file())
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("unknown");
            record(format_args!(
                "rust-panic-location {basename}:{}:{}",
                location.line(),
                location.column()
            ));
        }
        previous(info);
    }));
    mark(entry);
}

pub(super) fn is_active() -> bool {
    TRACE.get().is_some()
}

pub(super) fn mark(stage: &'static str) {
    record(format_args!("{stage}"));
}

pub(super) fn panel_exit(stage: &'static str, code: u32) {
    record(format_args!("{stage} panel-exit=0x{code:08X}"));
}

pub(super) fn subclass(stage: &'static str, message: u32, edge: &'static str) {
    let name = match message {
        WM_CLOSE => "WM_CLOSE",
        WM_DESTROY => "WM_DESTROY",
        WM_NCDESTROY => "WM_NCDESTROY",
        _ => return,
    };
    record(format_args!("{stage} {name} {edge}"));
}

fn record(line: Arguments<'_>) {
    if let Some(trace) = TRACE.get() {
        if let Ok(mut trace) = trace.try_lock() {
            if trace.lines < 64 {
                trace.lines += 1;
                let _ = writeln!(trace.file, "{line}");
            }
        }
    }
}

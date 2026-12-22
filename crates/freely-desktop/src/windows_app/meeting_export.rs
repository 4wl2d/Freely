//! Bind the native save dialog to one session and (for summaries) one
//! generation. A later callback must never write a replacement.
use super::diagnostics::NAME_TAKEN;
use super::meeting_layout::{SavedFile, TranscriptMark};
use super::{Desktop, LiveMeeting, MeetingFile, SetupWindow};
use anyhow::{bail, Context as _};
use freely_app::{TranscriptSlice, WrittenSummary};
use freely_desktop::meeting_export::{format_summary, format_transcript, Held};
use freely_storage::{DesktopSettingsStore, InterfaceLanguage};
use gpui::Context;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// Copy the selected state before leaving the GPUI thread. In particular,
// never block transcript publication while formatting or writing a long file.
struct Snapshot {
    /// Above the transcript, so the file opens with what matters.
    summary: Option<Arc<WrittenSummary>>,
    transcript: Option<TranscriptSlice>,
    /// The file opens with it.
    held: Option<Held>,
}

/// What a press on "Save and end" writes. A summary that is written joins
/// the transcript; it never replaces what was chosen.
fn kept(chosen: MeetingFile, end_after: bool, summary: bool) -> MeetingFile {
    match chosen {
        MeetingFile::Transcript if end_after && summary => MeetingFile::TranscriptAndSummary,
        chosen => chosen,
    }
}

impl Snapshot {
    fn text(&self, markdown: bool, language: InterfaceLanguage) -> String {
        let summary = self.summary.as_ref().map(|summary| {
            format_summary(summary.period, &summary.text, self.held, markdown, language)
        });
        // Once in a file is enough.
        let held = self.held.filter(|_| summary.is_none());
        let transcript = self
            .transcript
            .as_ref()
            .map(|transcript| format_transcript(transcript, held, markdown, language));
        let parts: Vec<_> = summary.into_iter().chain(transcript).collect();
        parts.join("\n")
    }

    fn publish(
        self,
        path: &Path,
        markdown: bool,
        language: InterfaceLanguage,
        save_failed: &'static str,
    ) -> anyhow::Result<()> {
        let directory = DesktopSettingsStore::default_directory().context(save_failed)?;
        if freely_storage::export_destination_is_managed(&directory, path).context(save_failed)? {
            match language {
                InterfaceLanguage::English => {
                    bail!("Choose a folder outside Freely's model and temporary files.")
                }
                InterfaceLanguage::Russian => {
                    bail!("Выберите папку вне каталогов моделей и временных файлов Freely.")
                }
            }
        }
        let text = self.text(markdown, language);
        freely_desktop::export_file::publish_new_file(path, text.as_bytes())
            .map_err(|error| not_saved(error, language, save_failed))
    }
}

/// Why nothing was written, in words that lead to a save that works.
fn not_saved(
    error: std::io::Error,
    language: InterfaceLanguage,
    save_failed: &'static str,
) -> anyhow::Error {
    let words = match (error.kind(), language) {
        (std::io::ErrorKind::AlreadyExists, InterfaceLanguage::English) => NAME_TAKEN.0,
        (std::io::ErrorKind::AlreadyExists, InterfaceLanguage::Russian) => NAME_TAKEN.1,
        _ => save_failed,
    };
    anyhow::Error::new(error).context(words)
}

/// What failed, then what to do about it. The panel shows the two parts of a
/// message that an empty line separates.
fn failure(
    live: &LiveMeeting,
    end_after: bool,
    language: InterfaceLanguage,
    reason: &str,
) -> String {
    let title = match (language, end_after && !live.broke_off()) {
        (InterfaceLanguage::English, true) => "Nothing was saved. The meeting is still running.",
        (InterfaceLanguage::Russian, true) => "Файл не сохранён. Встреча продолжается.",
        (InterfaceLanguage::English, false) => "The file was not saved.",
        (InterfaceLanguage::Russian, false) => "Файл не сохранён.",
    };
    format!("{title}\n\n{reason}")
}

/// Where a save goes and in which format. The Windows save dialog adds no
/// extension, so a typed name without one gets the format chosen in Freely.
/// A typed .md or .txt decides the format itself. What follows the dot of a
/// date, a version or an abbreviation is a part of the name.
fn destination(path: PathBuf, markdown: bool) -> (PathBuf, bool) {
    let typed = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase);
    match typed.as_deref() {
        Some("md" | "markdown") => (path, true),
        Some("txt") => (path, false),
        Some("log" | "text") => (path, markdown),
        _ => {
            let mut name = path.into_os_string();
            name.push(if markdown { ".md" } else { ".txt" });
            (PathBuf::from(name), markdown)
        }
    }
}

/// The local date and time to the minute: year, month, day, hour, minute.
type Minute = (u16, u16, u16, u16, u16);

fn local_minute() -> Minute {
    // SAFETY: GetLocalTime only writes the returned SYSTEMTIME.
    let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    (now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute)
}

/// A suggested name that sorts by date and time, such as
/// "Freely transcript 2026-12-21 14-30.md", so saves from different meetings
/// do not collide. Colons are not valid in Windows file names, so the time
/// uses a hyphen.
fn default_file_name(
    kind: MeetingFile,
    markdown: bool,
    language: InterfaceLanguage,
    (year, month, day, hour, minute): Minute,
) -> String {
    let stem = match (kind, language) {
        (MeetingFile::Summary, InterfaceLanguage::English) => "Freely summary",
        (MeetingFile::Summary, InterfaceLanguage::Russian) => "Итоги Freely",
        (_, InterfaceLanguage::English) => "Freely transcript",
        (_, InterfaceLanguage::Russian) => "Транскрипт Freely",
    };
    let extension = if markdown { "md" } else { "txt" };
    format!("{stem} {year:04}-{month:02}-{day:02} {hour:02}-{minute:02}.{extension}")
}

impl Desktop {
    /// What the page on screen says went wrong. The End page has a failure of
    /// its own.
    pub(super) fn failure(&self) -> Option<&str> {
        let end = self.meeting.as_ref().map(|live| &live.view);
        end.and_then(|view| view.end_error.as_deref())
            .or(self.error.as_deref())
    }
}

impl SetupWindow {
    /// Save… during the meeting suggests the format last chosen in the End
    /// dialog, Markdown unless the user picked plain text.
    pub(super) fn save_transcript(&mut self, cx: &mut Context<Self>) {
        let markdown = !self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .is_some_and(|live| live.view.end_plain_text);
        self.save_meeting_file(MeetingFile::Transcript, markdown, false, cx);
    }

    pub(super) fn save_meeting_file(
        &mut self,
        kind: MeetingFile,
        markdown: bool,
        end_after: bool,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let (meeting_unavailable, summary_missing, save_failed) =
            match desktop.settings.interface_language {
                InterfaceLanguage::English => (
                    "The meeting is no longer available.",
                    "The summary was replaced. Write it again, then save.",
                    "The folder may be read-only or gone, or the disk is full. Save again and choose another place.",
                ),
                InterfaceLanguage::Russian => (
                    "Встреча больше недоступна.",
                    "Итоги заменены. Напишите их снова и сохраните ещё раз.",
                    "Папка недоступна для записи или диск заполнен. Сохраните ещё раз в другое место.",
                ),
            };
        let Some(active) = desktop
            .meeting
            .as_mut()
            .filter(|active| !active.saving && active.confirm_end == end_after)
        else {
            return;
        };
        let Some(session_id) = active.status.session_id else {
            return;
        };
        let language = desktop.settings.interface_language;
        let written = active.answer.written_summary.as_ref();
        let kind = kept(kind, end_after, written.is_some());
        // The summary as it is now: a newer one that comes while the dialog
        // is open does not take its place in the file.
        let summary = match kind {
            MeetingFile::Transcript => None,
            MeetingFile::Summary | MeetingFile::TranscriptAndSummary => {
                if written.is_none() {
                    let words = failure(active, end_after, language, summary_missing);
                    active.view.end_error = Some(words);
                    cx.notify();
                    return;
                }
                written.cloned()
            }
        };
        active.saving = true;
        active.view.save_error = None;
        if end_after {
            // What went wrong last time is no news while it is tried again.
            active.view.end_error = None;
            desktop.error = None;
        }
        let name = default_file_name(kind, markdown, language, local_minute());
        let selection = cx.prompt_for_new_path(Path::new(""), Some(&name));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = selection.await.context(save_failed)?.context(save_failed)? else {
                    return Ok(None);
                };
                let (path, markdown) = destination(path, markdown);
                let saved = path.clone();
                let (runtime, snapshot, language, mark) = this.update(cx, |this, _| {
                    let desktop = this.desktop.as_ref().context(meeting_unavailable)?;
                    let active = desktop
                        .meeting
                        .as_ref()
                        .filter(|active| active.status.session_id == Some(session_id))
                        .context(meeting_unavailable)?;
                    let slices = active.meeting.slices();
                    let mut mark = TranscriptMark::default();
                    let transcript = if kind == MeetingFile::Summary {
                        None
                    } else {
                        let transcript = slices.transcript.borrow();
                        if transcript.segments.is_empty() && transcript.gaps.is_empty() {
                            bail!(meeting_unavailable);
                        }
                        mark = TranscriptMark::of(&transcript);
                        Some(transcript.clone())
                    };
                    let snapshot = Snapshot {
                        summary,
                        transcript,
                        held: active
                            .view
                            .began
                            .map(|began| Held::new(began, active.status.elapsed_seconds)),
                    };
                    Ok::<_, anyhow::Error>((
                        desktop.runtime.clone(),
                        snapshot,
                        desktop.settings.interface_language,
                        mark,
                    ))
                })??;
                runtime
                    .spawn_blocking(move || {
                        snapshot.publish(&path, markdown, language, save_failed)
                    })
                    .await
                    .context(save_failed)??;
                Ok::<_, anyhow::Error>(Some((saved, mark)))
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                let Some(desktop) = this.desktop.as_mut() else {
                    return;
                };
                let Some(active) = desktop
                    .meeting
                    .as_mut()
                    .filter(|active| active.status.session_id == Some(session_id))
                else {
                    return;
                };
                active.saving = false;
                let at = active.status.elapsed_seconds;
                let file = move |(path, contents)| SavedFile {
                    kind,
                    path,
                    at,
                    contents,
                };
                match result {
                    Ok(Some(saved)) if end_after => {
                        // The preparation page keeps the receipt, so the user
                        // learns where the file went after the panel closes.
                        desktop.last_saved = Some(file(saved));
                        this.end_meeting(cx);
                    }
                    Ok(Some(saved)) => active.view.saved = Some(file(saved)),
                    Err(error) => {
                        // The meeting may have broken off while the dialog was
                        // open.
                        let language = desktop.settings.interface_language;
                        let words = failure(active, end_after, language, &error.to_string());
                        // The End page shows its failure under the question,
                        // and Save… where the receipt goes.
                        let place = match end_after {
                            true => &mut active.view.end_error,
                            false => &mut active.view.save_error,
                        };
                        *place = Some(words);
                    }
                    Ok(None) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{GenerationId, MeetingPeriod};
    use std::time::Duration;

    #[test]
    fn a_name_typed_without_an_extension_keeps_the_chosen_format() {
        let path = |name: &str| PathBuf::from(format!(r"C:\Notes\{name}"));
        assert_eq!(
            destination(path("Interview notes"), true),
            (path("Interview notes.md"), true)
        );
        assert_eq!(
            destination(path("Interview notes"), false),
            (path("Interview notes.txt"), false)
        );
        assert_eq!(destination(path("a.TXT"), true), (path("a.TXT"), false));
        assert_eq!(destination(path("a.md"), false), (path("a.md"), true));
        assert_eq!(destination(path("a.log"), true), (path("a.log"), true));
        assert_eq!(
            destination(path("a.markdown"), false),
            (path("a.markdown"), true)
        );
        // Not every dot begins an extension.
        for name in ["Встреча 22.12.2026", "Call v1.2", "Acme Inc. call"] {
            for (markdown, extension) in [(true, "md"), (false, "txt")] {
                assert_eq!(
                    destination(path(name), markdown),
                    (path(&format!("{name}.{extension}")), markdown)
                );
            }
        }
    }

    #[test]
    fn a_name_that_is_taken_asks_for_a_new_one_and_not_for_another_folder() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("meeting.md");
        std::fs::write(&path, b"kept").unwrap();
        for (language, words) in [
            (InterfaceLanguage::English, NAME_TAKEN.0),
            (InterfaceLanguage::Russian, NAME_TAKEN.1),
        ] {
            let taken = freely_desktop::export_file::publish_new_file(&path, b"new").unwrap_err();
            assert_eq!(not_saved(taken, language, "full").to_string(), words);
            let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
            assert_eq!(not_saved(full, language, "full").to_string(), "full");
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"kept");
    }

    #[test]
    fn only_a_meeting_that_goes_on_is_said_to_be_running() {
        use crate::windows_app::session::DISCONNECTED;
        use InterfaceLanguage::{English, Russian};
        let mut live = crate::windows_app::surface_fixture::meeting_state(true);
        let title = |live: &LiveMeeting, end_after, language| {
            let words = failure(live, end_after, language, "Why.");
            words.strip_suffix("\n\nWhy.").unwrap().to_owned()
        };
        for (language, running, saved) in [
            (
                English,
                "Nothing was saved. The meeting is still running.",
                "The file was not saved.",
            ),
            (
                Russian,
                "Файл не сохранён. Встреча продолжается.",
                "Файл не сохранён.",
            ),
        ] {
            assert_eq!(title(&live, true, language), running);
            assert_eq!(title(&live, false, language), saved);
            let before = live.status.error.replace(DISCONNECTED.into());
            assert!(live.broke_off());
            assert_eq!(title(&live, true, language), saved);
            live.status.error = before;
        }
    }

    #[test]
    fn suggested_file_names_carry_the_local_date_time_and_format() {
        let minute = (2026, 12, 21, 9, 5);
        assert_eq!(
            default_file_name(
                MeetingFile::Transcript,
                true,
                InterfaceLanguage::English,
                minute
            ),
            "Freely transcript 2026-12-21 09-05.md"
        );
        assert_eq!(
            default_file_name(
                MeetingFile::Summary,
                false,
                InterfaceLanguage::Russian,
                minute
            ),
            "Итоги Freely 2026-12-21 09-05.txt"
        );
        assert_eq!(
            default_file_name(
                MeetingFile::Transcript,
                true,
                InterfaceLanguage::Russian,
                minute
            ),
            "Транскрипт Freely 2026-12-21 09-05.md"
        );
        assert!(!default_file_name(
            MeetingFile::Summary,
            true,
            InterfaceLanguage::English,
            minute
        )
        .contains(':'));
    }

    #[test]
    fn one_file_holds_the_written_summary_and_everything_that_was_heard() {
        use MeetingFile::{Summary as Only, Transcript, TranscriptAndSummary as Both};
        assert_eq!(kept(Transcript, true, true), Both);
        assert_eq!(kept(Transcript, true, false), Transcript);
        assert_eq!(kept(Only, true, true), Only);
        // Save… during the meeting says "transcript" and means it.
        assert_eq!(kept(Transcript, false, true), Transcript);

        let heard = crate::windows_app::surface_fixture::meeting_state(true).transcript;
        let words = heard.segments[0].text.clone();
        let period = MeetingPeriod::trailing(Duration::from_secs(120), Duration::from_secs(60));
        let both = Snapshot {
            summary: Some(Arc::new(WrittenSummary {
                generation: GenerationId::new(),
                period,
                text: "Ship on Friday.".into(),
            })),
            transcript: Some(heard),
            held: Some(Held::new(std::time::SystemTime::now(), 42. * 60.)),
        };
        for markdown in [true, false] {
            let text = both.text(markdown, InterfaceLanguage::Russian);
            // The date and the length stand once, at the top.
            assert_eq!(text.matches("42 мин").count(), 1);
            assert!(text.lines().take(3).any(|line| line.ends_with("42 мин")));
            let summary = text.find("Ship on Friday.").expect("the summary");
            assert!(text.find(&words).expect("the transcript") > summary);
        }
    }
}

//! An export confirmation belongs to a particular session document.
//! Replacing it invalidates retained buttons and outstanding save dialogs.
//!
//! The End page is a page of the meeting, not a dialog: a picture of the
//! whole call, what to keep of it, and in the water the way back and the one
//! button that names the outcome.
//!
//! What to keep resets each time the page opens: a summary belongs to one
//! meeting, so the page suggests Transcript when there is one, with the
//! summary in the same file once it is written. The file
//! format is remembered until Freely quits. A receipt for the saved file
//! stays on the panel until it is dismissed or the next meeting starts.
use super::compact::failure_reason;
use super::components::{small_button_width, Message as PageMessage};
use super::header::heading_width;
use super::meeting::{keycap_width, text_width};
use super::session::{reply_problem, SessionProblem};
use super::PanelView;
use crate::appearance::{theme, PANEL_INSET};
use crate::native::meeting_accessibility::{ControlState, Frame as AccessibilityFrame, Target};
use crate::preparation::page;
use crate::view::text;
use crate::Message;
use freely_desktop::ending::{
    answers_in_words, covers_meeting, length_in_words, SummaryFacts, SummaryState,
};
use freely_desktop::horizon;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role, Size};
use freely_desktop::theme::{radius, space, text as type_scale, Tone};
use freely_mac_host::protocol::{
    ExportDocument, MeetingLanguage, SessionSnapshot, TranscriptExport, TranscriptExportError,
    TranscriptExportFormat,
};
use gpui::{
    div, prelude::*, px, rems, rgb, AnyElement, App, ClickEvent, Div, KeyDownEvent, Pixels,
    Stateful, Window,
};
use std::cell::Cell;
use std::rc::Rc;
use uuid::Uuid;

pub(super) enum EndConfirmation {
    Confirm {
        revision: Uuid,
        error: Option<TranscriptExportError>,
    },
    ChoosingDestination {
        revision: Uuid,
        export: TranscriptExport,
    },
    Saving(TranscriptExport),
    Ending,
}

impl EndConfirmation {
    fn confirm(error: Option<TranscriptExportError>) -> Self {
        Self::Confirm {
            revision: Uuid::new_v4(),
            error,
        }
    }

    /// Escape keeps the meeting running only while the choices are shown.
    /// A save dialog, a pending save or a pending end has no Back.
    pub(super) fn back_revision(&self) -> Option<Uuid> {
        match self {
            Self::Confirm { revision, .. } => Some(*revision),
            _ => None,
        }
    }
}

/// What the end sheet keeps after the meeting ends, in the order of its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EndKeep {
    Transcript,
    Summary,
    Nothing,
}

struct Receipt {
    id: Uuid,
    document: ExportDocument,
    path: String,
    seconds: u64,
}

/// End page choices that outlive one page.
pub(super) struct Ending {
    /// What the person chose on this page. Until then the page suggests the
    /// most it can keep, so words that arrive late are never left out.
    keep: Option<EndKeep>,
    format: TranscriptExportFormat,
    receipt: Option<Receipt>,
    /// The person asked for a summary here, so the page says when it could
    /// not be written. What is kept stays as it was.
    asked_summary: bool,
    /// The page was opened from the compact strip, so Keep meeting running
    /// goes back to it.
    from_strip: bool,
    /// The choice that was brought into sight last.
    in_sight: Rc<Cell<Option<EndKeep>>>,
}

impl Default for Ending {
    fn default() -> Self {
        Self {
            keep: None,
            format: TranscriptExportFormat::Markdown,
            receipt: None,
            asked_summary: false,
            from_strip: false,
            in_sight: Rc::default(),
        }
    }
}

/// How the End page uses the panel.
#[derive(Clone, Copy)]
struct EndLayout {
    /// The width of the page.
    content: f32,
    /// A small panel or large text: rows move together and the picture
    /// stands beside the question.
    close: bool,
    /// Too narrow for its text: what stands side by side goes underneath.
    narrow: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EndChoice {
    SaveTranscript(TranscriptExportFormat),
    SaveSummary(TranscriptExportFormat),
    EndWithoutSaving,
    Cancel,
    Keep(EndKeep),
    Format(TranscriptExportFormat),
    GenerateSummary,
    /// Receipt actions carry the receipt id instead of a sheet revision.
    ShowSaved,
    DismissSaved,
}

pub(crate) enum EndChoiceEffect {
    ChooseDestination(TranscriptExport),
    End,
    Cancelled,
    /// Ask for the summary. The page stays and shows it being written.
    GenerateSummary,
    Updated,
    Reveal(String),
}

/// Says where the audio goes, with the sign of the cloud.
fn cloud_fact(words: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(space::XS))
        .child(icon_sized(Icon::Cloud, rems(0.875)).flex_none())
        .child(div().min_w_0().child(words))
}

impl PanelView {
    /// A cancelled sheet must not leave a retained panel in the choosing
    /// state. An export already handed to the host still owns its receipt.
    pub(crate) fn cancel_destination(&mut self) {
        if matches!(
            self.end_confirmation,
            Some(EndConfirmation::ChoosingDestination { .. })
        ) {
            self.end_confirmation = Some(EndConfirmation::confirm(None));
        }
    }

    pub(super) fn reconcile_export(&mut self, running: bool, snapshot: &SessionSnapshot) -> bool {
        let export_expired = matches!(&self.end_confirmation,
            Some(EndConfirmation::ChoosingDestination { export, .. })
                if snapshot.export_session_id(&export.document) != Some(export.session_id.as_str())
        );
        if !running {
            // The session ends only after a successful save. A failed save
            // keeps the meeting running and reports TranscriptExportFailed.
            if let Some(EndConfirmation::Saving(export)) = &self.end_confirmation {
                if self.session_running && snapshot.error.is_none() {
                    self.ending.receipt = Some(Receipt {
                        id: Uuid::new_v4(),
                        document: export.document.clone(),
                        path: export.destination.clone(),
                        seconds: self.session.elapsed_seconds,
                    });
                }
            }
            self.end_confirmation = None;
            self.ending.asked_summary = false;
        } else {
            self.ending.receipt = None;
            if snapshot.summary_export.is_some()
                && self.session.summary_export != snapshot.summary_export
            {
                // The one that was asked for is here. A later failure is
                // about something else.
                self.ending.asked_summary = false;
            }
            if export_expired {
                self.end_confirmation = Some(EndConfirmation::confirm(Some(
                    TranscriptExportError::Unavailable,
                )));
            } else if let Some(EndConfirmation::Confirm { revision, .. }) =
                &mut self.end_confirmation
            {
                if self.session.transcript_export_id != snapshot.transcript_export_id
                    || self.session.summary_export != snapshot.summary_export
                {
                    // An action sampled for an older document cannot select its replacement.
                    *revision = Uuid::new_v4();
                }
            }
        }
        export_expired
    }

    fn keep_available(&self, keep: EndKeep) -> bool {
        match keep {
            EndKeep::Transcript => self.session.transcript_export_id.is_some(),
            EndKeep::Summary => self.session.summary_export.is_some(),
            EndKeep::Nothing => true,
        }
    }

    /// The selection the page shows. A document that disappeared while the
    /// page was open can no longer be chosen. The page then suggests the
    /// other one, never to lose everything. A summary that gets written goes
    /// into the transcript's file, so it never takes the transcript's place.
    pub(super) fn end_keep(&self) -> EndKeep {
        self.ending
            .keep
            .into_iter()
            .chain([EndKeep::Transcript, EndKeep::Summary])
            .find(|keep| self.keep_available(*keep))
            .unwrap_or(EndKeep::Nothing)
    }

    /// Neither words nor answers yet, so ending deletes nothing.
    fn nothing_to_keep(&self) -> bool {
        !self.keep_available(EndKeep::Transcript)
            && !self.keep_available(EndKeep::Summary)
            && self.session.answer.trim().is_empty()
    }

    fn summary_state(&self) -> SummaryState {
        let session = &self.session;
        SummaryState::of(SummaryFacts {
            written: session
                .summary_export
                .as_ref()
                .map(|summary| summary.period_label.as_str()),
            seconds: session.elapsed_seconds,
            writing: self.meeting_ui.writing_summary(session),
            transcribes_only: session.transcription_only,
            heard: session.transcript_export_id.is_some(),
            listens: session.accepts_questions()
                && self.preparation.is_some()
                && !self.screen_picker.blocks_questions(),
            failed: self.summary_failure(),
        })
    }

    /// The sound of this meeting still leaves the Mac.
    fn sends_audio(&self) -> bool {
        self.session.cloud_speech_active && !self.session.cloud_speech_revoked
    }

    /// Why the summary that was asked for on this page did not come.
    fn summary_failure(&self) -> Option<String> {
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian).to_owned();
        Some(
            match reply_problem(&self.session).filter(|_| self.ending.asked_summary)? {
                SessionProblem::Answer(error) => failure_reason(error, language)
                    .unwrap_or_else(|| tr("Try again.", "Повторите попытку.")),
                SessionProblem::NotEnoughContext => {
                    tr("Too little was said yet.", "Пока сказано слишком мало.")
                }
                SessionProblem::NeedsQuestion | SessionProblem::Other(_) => {
                    tr("Try again in a moment.", "Повторите чуть позже.")
                }
                SessionProblem::SystemPause | SessionProblem::Source(..) => return None,
            },
        )
    }

    /// The commit the sheet's outcome button sends for the current choice.
    fn end_commit(&self) -> EndChoice {
        match self.end_keep() {
            EndKeep::Transcript => EndChoice::SaveTranscript(self.ending.format),
            EndKeep::Summary => EndChoice::SaveSummary(self.ending.format),
            EndKeep::Nothing => EndChoice::EndWithoutSaving,
        }
    }

    pub(crate) fn choose_end(
        &mut self,
        revision: Uuid,
        choice: EndChoice,
    ) -> Option<EndChoiceEffect> {
        if matches!(choice, EndChoice::ShowSaved | EndChoice::DismissSaved) {
            let receipt = self
                .ending
                .receipt
                .as_ref()
                .filter(|receipt| receipt.id == revision && !self.session_running)?;
            if choice == EndChoice::ShowSaved {
                return Some(EndChoiceEffect::Reveal(receipt.path.clone()));
            }
            self.ending.receipt = None;
            return Some(EndChoiceEffect::Updated);
        }
        if !self.session_running
            || self.compact_meeting
            || self.settings.is_some()
            || !matches!(&self.end_confirmation,
                Some(EndConfirmation::Confirm { revision: current, .. }) if *current == revision)
        {
            return None;
        }
        let keep = self.end_keep();
        let (document, format) = match choice {
            EndChoice::Keep(next) => {
                if !self.keep_available(next) || next == keep {
                    return None;
                }
                self.ending.keep = Some(next);
                return Some(EndChoiceEffect::Updated);
            }
            EndChoice::Format(format) => {
                if format == self.ending.format {
                    return None;
                }
                self.ending.format = format;
                return Some(EndChoiceEffect::Updated);
            }
            EndChoice::GenerateSummary => {
                if !self.summary_state().can_write() {
                    return None;
                }
                self.ending.asked_summary = true;
                return Some(EndChoiceEffect::GenerateSummary);
            }
            // A retained button for another outcome cannot act on the
            // current choice.
            commit if commit != self.end_commit() && commit != EndChoice::Cancel => return None,
            EndChoice::SaveTranscript(format) => (
                match &self.session.summary_export {
                    Some(summary) => ExportDocument::TranscriptWithSummary {
                        answer_id: summary.answer_id.clone(),
                    },
                    None => ExportDocument::Transcript,
                },
                format,
            ),
            EndChoice::SaveSummary(format) => (
                ExportDocument::Summary {
                    answer_id: self.session.summary_export.as_ref()?.answer_id.clone(),
                },
                format,
            ),
            EndChoice::EndWithoutSaving => {
                self.end_confirmation = Some(EndConfirmation::Ending);
                return Some(EndChoiceEffect::End);
            }
            EndChoice::Cancel => {
                self.end_confirmation = None;
                return Some(EndChoiceEffect::Cancelled);
            }
            EndChoice::ShowSaved | EndChoice::DismissSaved => return None,
        };
        let language = self.preparation.as_ref()?.choices.interface_language;
        let session_id = self.session.export_session_id(&document)?.to_string();
        let export = TranscriptExport {
            session_id,
            document,
            format,
            language,
            destination: String::new(),
        };
        self.end_confirmation = Some(EndConfirmation::ChoosingDestination {
            revision,
            export: export.clone(),
        });
        Some(EndChoiceEffect::ChooseDestination(export))
    }

    pub(crate) fn received_destination(
        &mut self,
        revision: Uuid,
        result: Result<Option<TranscriptExport>, TranscriptExportError>,
    ) -> Option<TranscriptExport> {
        let Some(EndConfirmation::ChoosingDestination {
            revision: current,
            export: pending,
        }) = &self.end_confirmation
        else {
            return None;
        };
        if revision != *current {
            return None;
        }
        match result {
            Ok(Some(export))
                if self.session_running
                    && pending.format == export.format
                    && pending.document == export.document
                    && pending.session_id == export.session_id
                    && self.session.export_session_id(&export.document)
                        == Some(export.session_id.as_str()) =>
            {
                self.end_confirmation = Some(EndConfirmation::Saving(export.clone()));
                Some(export)
            }
            Ok(Some(_)) => {
                self.end_confirmation = Some(EndConfirmation::confirm(Some(
                    TranscriptExportError::Unavailable,
                )));
                None
            }
            Ok(None) => {
                self.end_confirmation = Some(EndConfirmation::confirm(None));
                None
            }
            Err(error) => {
                self.end_confirmation = Some(EndConfirmation::confirm(Some(error)));
                None
            }
        }
    }

    pub(crate) fn export_failed(&mut self, error: TranscriptExportError) {
        if matches!(self.end_confirmation, Some(EndConfirmation::Saving(_))) {
            self.end_confirmation = Some(EndConfirmation::confirm(Some(error)));
        }
    }

    pub(crate) fn can_confirm_end(&self) -> bool {
        self.session_running && self.preparation.is_some() && self.end_confirmation.is_none()
    }

    pub(crate) fn confirm_end(&mut self) {
        if self.can_confirm_end() {
            self.ending.keep = None;
            self.ending.in_sight.set(None);
            self.end_confirmation = Some(EndConfirmation::confirm(None));
            // The question about stopping cloud audio lives in the body the
            // end choices replace, so it is not kept behind them.
            self.meeting_ui.confirm_stop_cloud = false;
        }
    }

    /// Remember where the End page was opened.
    pub(crate) fn note_end_from_strip(&mut self, strip: bool) {
        self.ending.from_strip = strip;
    }

    /// Whether Keep meeting running goes back to the strip.
    pub(crate) fn end_came_from_strip(&self) -> bool {
        self.ending.from_strip
    }

    fn end_send(
        &self,
        revision: Uuid,
        choice: EndChoice,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static + use<> {
        let send = self.send.clone();
        move |_, _, _| {
            let _ = send.send(Message::EndChoice(revision, choice));
        }
    }

    /// The End page. The choices scroll, the question's two answers stay in
    /// the water. A `small_panel` draws the page closer together.
    pub(super) fn render_end(
        &self,
        panel: Div,
        state: &EndConfirmation,
        small_panel: bool,
        width: Pixels,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Div {
        let language = self.settings_language();
        let scale = self.text_scale();
        let layout = EndLayout {
            content: f32::from(width) - 2.0 * PANEL_INSET,
            close: small_panel || scale > 1.25,
            narrow: self.narrow_header(width),
        };
        let focus = self
            .preparation
            .as_ref()
            .and_then(|prep| prep.setup_focus.clone());
        // Return saves only while no control has focus. It never deletes.
        let save = state
            .back_revision()
            .map(|revision| (revision, self.end_commit()))
            .filter(|(_, commit)| *commit != EndChoice::EndWithoutSaving);
        let page = div()
            .id("end-page")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .when_some(focus.clone(), |page, focus| page.track_focus(&focus))
            .when_some(focus.zip(save), |page, (focus, (revision, commit))| {
                let send = self.send.clone();
                page.on_key_down(move |event: &KeyDownEvent, window, cx| {
                    let key = &event.keystroke;
                    if key.key == "enter"
                        && !key.modifiers.modified()
                        && !event.is_held
                        && focus.is_focused(window)
                    {
                        cx.stop_propagation();
                        let _ = send.send(Message::EndChoice(revision, commit));
                    }
                })
            });
        panel.child(
            page.child(
                // A separate scroll area always opens at the question, even
                // after the transcript followed a long meeting to its last
                // line.
                page::area(
                    "end-choices",
                    div()
                        .id("end-choices")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .mb(px(horizon::clearance(scale)))
                        .mx(px(-PANEL_INSET))
                        .px(px(PANEL_INSET + page::INSET))
                        .child(page::uncut(
                            page::stack()
                                .flex_none()
                                .gap(px(if layout.close { space::M } else { space::L }))
                                .child(self.end_question(state, layout, language, accessibility))
                                .child(self.end_choices(state, layout, language, accessibility)),
                        )),
                ),
            )
            .child(self.end_footer(state, width, language, accessibility)),
        )
    }

    /// The length of the meeting and its answers in words, such as
    /// "42 min · 3 answers".
    fn end_facts(&self, language: MeetingLanguage) -> (String, Option<String>) {
        let answers = self.meeting_ui.answers;
        let russian = language == MeetingLanguage::Russian;
        (
            length_in_words(self.session.elapsed_seconds, russian),
            (answers > 0).then(|| answers_in_words(answers, russian)),
        )
    }

    /// The question with a picture of the whole call. What went wrong with
    /// a save takes the picture's place, so the choices stay where they are.
    fn end_question(
        &self,
        state: &EndConfirmation,
        layout: EndLayout,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Div {
        let theme = theme();
        let p = theme.palette;
        let tr = |english, russian| text(language, english, russian);
        let title = tr("End this meeting?", "Завершить эту встречу?");
        let (length, answers) = self.end_facts(language);
        let rem = 16.0 * self.text_scale();
        let spoken_facts = format!("{length} · {}", answers.as_deref().unwrap_or_default());
        let facts = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(space::S))
            .text_size(type_scale::body())
            .text_color(rgb(p.muted))
            .child(length)
            .when_some(answers, |facts, answers| {
                facts.child("·").child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .child(icon_sized(Icon::Hint, rems(0.875)).text_color(rgb(p.insight)))
                        .child(answers),
                )
            });
        // One more fact while sound still leaves the Mac. Beside the title
        // of a small panel it is as short as the room is. At large text it
        // stands under the choices, so that all of them stay in sight.
        let cloud = self.sends_audio() && !layout.narrow;
        let asked = heading_width(title, rem) * 1.25 / 0.9375;
        let known = text_width(&spoken_facts, rem) + 2.0 * rem;
        let left = layout.content - asked - known - 2.0 * space::XXL;
        let sending = [
            tr(
                "audio goes to the cloud until the meeting ends",
                "звук отправляется в облако до конца встречи",
            ),
            tr("Cloud transcription", "Облачная расшифровка"),
        ]
        .into_iter()
        .find(|words| !layout.close || text_width(words, rem) + rem <= left)
        .unwrap_or(tr("Cloud", "Облако"));
        let left = if cloud {
            left - text_width(sending, rem) - 2.0 * rem
        } else {
            left
        };
        let facts = facts.when(cloud, |facts| facts.child("·").child(cloud_fact(sending)));
        let marker = accessibility
            .map(|frame| frame.marker(Target::EndPrompt, title.into(), Some(title.into())));
        let picture = |height: f32| horizon::call(theme, &self.trace, height * self.text_scale());
        let error = match state {
            EndConfirmation::Confirm { error, .. } => error.as_ref(),
            _ => None,
        };
        let problem = error.map(|error| {
            let title = tr(
                "Nothing was saved. The meeting is still running.",
                "Файл не сохранён. Встреча продолжается.",
            );
            let body = self.save_problem(error, language);
            PageMessage {
                tone: Tone::Danger,
                title: title.into(),
                body: Some(body.clone().into()),
                fixes: Vec::new(),
                dismiss: None,
            }
            .pane(theme)
            .mx(px(-page::INSET))
            .relative()
            .when_some(accessibility, |pane, frame| {
                pane.child(frame.marker(Target::EndStatus, title.into(), Some(body)))
            })
        });
        // The question, its facts and the picture share one line of a small
        // panel, as far as they fit.
        let page = if layout.close {
            page::stack().flex_none().child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(space::L))
                    .child(kit::title(theme, title).relative().children(marker))
                    .when(!layout.narrow || left >= 0.0, |row| row.child(facts))
                    .when(problem.is_none() && left >= 120.0, |row| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .pl(px(space::S))
                                .child(picture(26.)),
                        )
                    }),
            )
        } else {
            // The headline of every page, with the facts close under it.
            page::stack()
                .flex_none()
                .child(
                    div()
                        .mx(px(-page::INSET))
                        .child(page::headline(title).marker(marker)),
                )
                .child(facts.mt(px(-space::M)))
                .when(problem.is_none(), |page| {
                    let height = if self.page.height < 600. { 48. } else { 64. };
                    page.child(div().pt(px(space::M)).child(picture(height)))
                })
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(space::M))
            .child(page)
            .children(problem)
    }

    /// Why the file was not saved and what to do about it.
    fn save_problem(&self, error: &TranscriptExportError, language: MeetingLanguage) -> String {
        let tr = |english, russian| text(language, english, russian);
        match error {
            TranscriptExportError::Unavailable => tr(
                "What you chose is not available any more. Check the choice below, then save again.",
                "Выбранное больше недоступно. Проверьте выбор ниже и сохраните ещё раз.",
            )
            .into(),
            TranscriptExportError::Destination => {
                let ending = self.ending.format.extension();
                match language {
                    MeetingLanguage::Russian => format!(
                        "Имя файла должно заканчиваться на .{ending}. Сохраните ещё раз."
                    ),
                    _ => format!("The file name has to end in .{ending}. Save it again."),
                }
            }
            TranscriptExportError::ManagedDestination => tr(
                "That folder belongs to Freely's own files. Save again and choose another one.",
                "Эта папка нужна самому Freely. Сохраните ещё раз и выберите другую.",
            )
            .into(),
            TranscriptExportError::WriteFailed => tr(
                "The folder may be read-only or gone, or the disk is full. Save again and choose another place.",
                "Папка недоступна для записи или диск заполнен. Сохраните ещё раз в другое место.",
            )
            .into(),
        }
    }

    /// What to keep, as three plain choices, with the file format beside
    /// the heading and where it all goes underneath.
    fn end_choices(
        &self,
        state: &EndConfirmation,
        layout: EndLayout,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Div {
        let theme = theme();
        let p = theme.palette;
        let tr = |english, russian| text(language, english, russian);
        // While a file is chosen or saved the page stays as it was, and
        // nothing in it can change.
        let revision = state.back_revision();
        let keep = self.end_keep();
        let row = |id, title, detail: String, choice| {
            self.end_row(
                id,
                title,
                detail,
                choice,
                revision,
                layout.close,
                accessibility,
            )
        };
        let summary = self.summary_state();
        // One that was written goes into the file, also while a newer one is
        // on its way.
        let written = self.keep_available(EndKeep::Summary);
        // At large text the line under the choices can be out of sight, so
        // each choice says itself what is lost.
        let transcript = if !self.keep_available(EndKeep::Transcript) {
            tr("Nothing was said yet", "Пока никто ничего не сказал")
        } else if layout.narrow {
            tr("Everything else is deleted", "Остальное будет удалено")
        } else if written {
            tr(
                "The summary first, then what Freely heard",
                "Сначала итоги, затем всё, что услышал Freely",
            )
        } else {
            tr(
                "What Freely heard, with speakers and times",
                "Что услышал Freely: кто говорил и когда",
            )
        };
        let summary_detail = match &summary {
            SummaryState::Written(period) | SummaryState::Older(period) => {
                let whole = covers_meeting(period, self.session.elapsed_seconds);
                let lost = tr("The transcript is deleted", "Транскрипт будет удалён");
                match (language, whole) {
                    (_, true) if layout.narrow => lost.into(),
                    // It also says why a new one is offered.
                    (MeetingLanguage::Russian, false) if layout.narrow => {
                        format!("Только за {period}. {lost}")
                    }
                    (_, false) if layout.narrow => format!("Covers only {period}. {lost}"),
                    (MeetingLanguage::Russian, true) => format!("Готовы, за {period}"),
                    (MeetingLanguage::Russian, false) => {
                        format!("За {period}, не за всю встречу")
                    }
                    (_, true) => format!("Written, covers {period}"),
                    (_, false) => format!("Covers {period}, not the whole meeting"),
                }
            }
            SummaryState::Writing => {
                tr("Writing the last 5 minutes…", "Пишем за последние 5 минут…").into()
            }
            SummaryState::Failed(reason) if written => format!(
                "{} {reason}",
                tr("The new one wasn't written.", "Новые не написаны.")
            ),
            SummaryState::Failed(reason) => {
                format!("{} {reason}", tr("Not written.", "Не написаны."))
            }
            // One line beside the button that writes it, so that the last
            // choice stays in sight.
            SummaryState::Missing if layout.narrow => {
                tr("For the last 5 minutes", "За последние 5 минут").into()
            }
            SummaryState::Missing => tr(
                "Not written yet. It covers the last 5 minutes",
                "Пока нет. Будут за последние 5 минут",
            )
            .into(),
            SummaryState::Unavailable(english, russian) => tr(english, russian).into(),
        };
        let nothing = if self.nothing_to_keep() {
            tr("There is nothing to delete yet", "Удалять пока нечего")
        } else {
            tr(
                "Everything from this meeting is deleted",
                "Всё из этой встречи будет удалено",
            )
        };
        let format = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::M))
            .child(kit::help(theme, tr("Save as", "Формат")))
            .child(
                kit::segmented(theme)
                    .child(self.end_segment(
                        "end-format-markdown",
                        "Markdown",
                        TranscriptExportFormat::Markdown,
                        revision,
                        accessibility,
                    ))
                    .child(self.end_segment(
                        "end-format-text",
                        tr("Plain text", "Обычный текст"),
                        TranscriptExportFormat::Text,
                        revision,
                        accessibility,
                    )),
            );
        let title = |short: (&'static str, &'static str), whole: (&'static str, &'static str)| {
            let (english, russian) = if layout.narrow { whole } else { short };
            tr(english, russian)
        };
        // At large text the choices come first, and the format after them.
        let (beside, after) = if layout.narrow {
            (None, Some(page::whole(format.py(px(space::XS)))))
        } else {
            (Some(format), None)
        };
        // At large text the choices say themselves what they are about, so
        // all of them fit without a heading.
        let heading = (!layout.narrow).then(|| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x(px(space::L))
                .gap_y(px(space::S))
                .child(kit::heading(
                    theme,
                    tr("What should Freely save?", "Что сохранить?"),
                ))
                .children(beside)
        });
        let in_sight = self.ending.in_sight.clone();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(if layout.close { space::XS } else { space::S }))
            .children(heading)
            .child(
                page::choices()
                    .on_children_prepainted(move |rows, window, _| {
                        if in_sight.replace(Some(keep)) != Some(keep) {
                            page::show_here(vec![rows[keep as usize]], window);
                        }
                    })
                    .child(row(
                        "end-keep-transcript",
                        if written {
                            title(
                                ("Transcript and summary", "Транскрипт и итоги"),
                                (
                                    "Save transcript and summary",
                                    "Сохранить транскрипт и итоги",
                                ),
                            )
                        } else {
                            title(
                                ("Transcript", "Транскрипт"),
                                ("Save the transcript", "Сохранить транскрипт"),
                            )
                        },
                        transcript.into(),
                        EndKeep::Transcript,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_x(px(space::M))
                            .child(
                                row(
                                    "end-keep-summary",
                                    if written {
                                        title(
                                            ("Summary only", "Только итоги"),
                                            ("Save only the summary", "Сохранить только итоги"),
                                        )
                                    } else {
                                        title(
                                            ("Summary", "Итоги"),
                                            ("Save the summary", "Сохранить итоги"),
                                        )
                                    },
                                    summary_detail,
                                    EndKeep::Summary,
                                )
                                .flex_1(),
                            )
                            .children(
                                self.end_summary_fix(&summary, language, revision, accessibility)
                                    .map(page::whole),
                            ),
                    )
                    .child(row(
                        "end-keep-nothing",
                        tr("Don't save", "Не сохранять"),
                        nothing.into(),
                        EndKeep::Nothing,
                    )),
            )
            .children(after)
            // Where the audio goes is never left out.
            .when(layout.narrow && self.sends_audio(), |page| {
                page.child(page::whole(
                    cloud_fact(tr("Audio goes to the cloud", "Звук уходит в облако"))
                        .text_size(type_scale::body())
                        .text_color(rgb(p.muted)),
                ))
            })
            .child(page::whole({
                let words = self.end_consequence(state, keep, language);
                kit::help(theme, words.unwrap_or("\u{a0}"))
                    .text_color(rgb(p.muted))
                    .relative()
                    .when_some(accessibility.zip(words), |line, (frame, words)| {
                        line.child(frame.marker(
                            Target::EndConsequence,
                            words.into(),
                            Some(words.into()),
                        ))
                    })
            }))
    }

    /// Where the kept copy goes, and what happens to the rest. Once the
    /// person decided it says what the end still waits for.
    fn end_consequence(
        &self,
        state: &EndConfirmation,
        keep: EndKeep,
        language: MeetingLanguage,
    ) -> Option<&'static str> {
        let tr = |english, russian| text(language, english, russian);
        match state {
            EndConfirmation::Confirm { .. } => {}
            EndConfirmation::ChoosingDestination { .. } | EndConfirmation::Saving(_) => {
                return Some(tr(
                    "The meeting ends only after the file is saved.",
                    "Встреча завершится только после сохранения файла.",
                ))
            }
            EndConfirmation::Ending => return None,
        }
        Some(match keep {
            EndKeep::Nothing if self.nothing_to_keep() => tr(
                "Freely stops listening when you end the meeting.",
                "После завершения Freely перестанет слушать.",
            ),
            EndKeep::Nothing => tr(
                "This can't be undone. Freely keeps no copy of its own.",
                "Отменить это нельзя. Своей копии у Freely нет.",
            ),
            _ if self.summary_state() == SummaryState::Writing => tr(
                "Ending now stops the summary. Next you choose where to save the file.",
                "Если завершить сейчас, итоги не допишутся. Дальше вы выберете, куда сохранить файл.",
            ),
            EndKeep::Summary => tr(
                "Next you choose where to save the file. The transcript is deleted.",
                "Дальше вы выберете, куда сохранить файл. Транскрипт будет удалён.",
            ),
            EndKeep::Transcript => tr(
                "Next you choose where to save the file. Everything else is deleted.",
                "Дальше вы выберете, куда сохранить файл. Остальное будет удалено.",
            ),
        })
    }

    /// One thing to keep, or nothing. What cannot be kept stays with the
    /// reason in full strength, and only its title steps back.
    #[allow(clippy::too_many_arguments)]
    fn end_row(
        &self,
        id: &'static str,
        title: &'static str,
        detail: String,
        keep: EndKeep,
        revision: Option<Uuid>,
        close: bool,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Stateful<Div> {
        let theme = theme();
        let p = theme.palette;
        let selected = self.end_keep() == keep;
        let available = self.keep_available(keep);
        let failed =
            keep == EndKeep::Summary && matches!(self.summary_state(), SummaryState::Failed(_));
        let choice = EndChoice::Keep(keep);
        let words = |title: Div| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .when(close, |words| words.line_height(rems(1.125)))
                .child(page::whole(title))
                .child(
                    page::stack()
                        .child(page::lines(type_scale::caption(), {
                            let detail = detail.clone();
                            move || {
                                kit::row_detail(theme, detail.clone())
                                    .when(failed, |line| line.text_color(rgb(p.warning)))
                            }
                        }))
                        .relative()
                        .when_some(
                            accessibility.filter(|_| keep == EndKeep::Summary && available),
                            |line, frame| {
                                line.child(frame.marker(
                                    Target::EndSummary,
                                    detail.clone(),
                                    Some(detail.clone()),
                                ))
                            },
                        ),
                )
        };
        // The whole page waits while a file is chosen or saved.
        let waits = revision.is_none();
        let row = if available {
            let row = kit::choice_row(theme, id, Mark::Radio, selected, waits)
                .child(words(kit::row_title(theme, title)));
            match revision {
                Some(revision) => row.on_click(self.end_send(revision, choice)),
                None => row,
            }
        } else {
            let mark = if keep == EndKeep::Summary && self.summary_state() == SummaryState::Writing
            {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(rems(1.))
                    .child(kit::spinner(theme, "end-summary-writing"))
            } else if waits && theme.fades() {
                kit::choice_mark(theme, Mark::Radio, false)
            } else {
                kit::choice_mark_off(theme, Mark::Radio, false)
            };
            let ink = if theme.system_colors || (waits && !theme.fades()) {
                p.disabled
            } else {
                p.muted
            };
            // The same measures as an available row.
            let row = div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(space::M + 2.))
                .min_h(Size::Regular.height())
                .px(px(space::M + 2.))
                .py(px(space::S))
                .rounded(px(radius::CONTROL))
                .when(theme.contrast, |row| {
                    row.border_1().border_color(theme.hairline())
                })
                .text_size(type_scale::body())
                .child(mark)
                .child(words(kit::row_title(theme, title).text_color(rgb(ink))));
            if waits {
                kit::faded(theme, row)
            } else {
                row
            }
        };
        // VoiceOver reads the row as a radio button with its selection, and
        // what it keeps, or why it cannot, as its help.
        row.relative()
            .child(page::row_bounds())
            .when(close, |row| row.py(px(space::XXS)))
            .when_some(accessibility.zip(revision), |row, (frame, revision)| {
                row.child(frame.end_choice_marker_with_state(
                    title,
                    Some(detail),
                    revision,
                    choice,
                    ControlState::radio(selected).enabled(available),
                ))
            })
    }

    /// "Write it now" beside a summary that does not exist yet, or a new one
    /// beside a summary from the middle of the call.
    fn end_summary_fix(
        &self,
        summary: &SummaryState,
        language: MeetingLanguage,
        revision: Option<Uuid>,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Option<Stateful<Div>> {
        let revision = revision?;
        let (label, glyph) = match summary {
            SummaryState::Missing => (
                text(language, "Write it now", "Написать сейчас"),
                Icon::Summary,
            ),
            SummaryState::Older(_) => (
                text(language, "Write a new one", "Написать новые"),
                Icon::Summary,
            ),
            SummaryState::Failed(_) => (text(language, "Try again", "Повторить"), Icon::Retry),
            SummaryState::Written(_) | SummaryState::Writing | SummaryState::Unavailable(..) => {
                return None
            }
        };
        let theme = theme();
        let choice = EndChoice::GenerateSummary;
        Some(
            kit::button("end-generate-summary", label)
                .role(Role::Insight)
                .size(Size::Small)
                .icon(glyph)
                .build(theme)
                // As far in as the words of the rows.
                .ml(rems(1.))
                .mr(px(page::ROW_REACH))
                .relative()
                .on_click(self.end_send(revision, choice))
                .when_some(accessibility, |button, frame| {
                    button.child(frame.end_choice_marker(label, None, revision, choice))
                }),
        )
    }

    /// One file format. It stays in place while nothing is kept, disabled.
    fn end_segment(
        &self,
        id: &'static str,
        label: &'static str,
        format: TranscriptExportFormat,
        revision: Option<Uuid>,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Stateful<Div> {
        let selected = self.ending.format == format;
        let choice = EndChoice::Format(format);
        let usable = revision.filter(|_| self.end_keep() != EndKeep::Nothing);
        kit::segment_state(theme(), id, label, selected, usable.is_none())
            .relative()
            .when_some(usable, |segment, revision| {
                segment.on_click(self.end_send(revision, choice))
            })
            .when_some(accessibility.zip(revision), |segment, (frame, revision)| {
                // A radio button reads its own selection.
                segment.child(frame.end_choice_marker_with_state(
                    label,
                    None,
                    revision,
                    choice,
                    ControlState::radio(selected).enabled(usable.is_some()),
                ))
            })
    }

    /// The way back at the left and the one button that names the outcome
    /// at the right, or what is happening once it was pressed.
    fn end_footer(
        &self,
        state: &EndConfirmation,
        width: Pixels,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Div {
        let theme = theme();
        let tr = |english, russian| text(language, english, russian);
        let scale = self.text_scale();
        let footer = kit::footer(scale, PANEL_INSET);
        let pending = match state {
            EndConfirmation::Confirm { .. } => None,
            EndConfirmation::ChoosingDestination { .. } => Some(tr(
                "Choose where to save the file…",
                "Выберите, куда сохранить файл…",
            )),
            EndConfirmation::Saving(_) => Some(tr("Saving the file…", "Сохраняем файл…")),
            EndConfirmation::Ending => Some(tr("Ending the meeting…", "Завершаем встречу…")),
        };
        if let Some(label) = pending {
            return footer.pl(px(space::XS)).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::M))
                    .child(kit::spinner(theme, "end-pending"))
                    .child(kit::help(theme, label))
                    .relative()
                    .when_some(accessibility, |row, frame| {
                        row.child(frame.marker(Target::EndStatus, label.into(), Some(label.into())))
                    }),
            );
        }
        let Some(revision) = state.back_revision() else {
            return footer;
        };
        let commit = self.end_commit();
        let (outcome, role) = match commit {
            EndChoice::EndWithoutSaving if self.nothing_to_keep() => {
                (tr("End meeting", "Завершить встречу"), Role::Primary)
            }
            EndChoice::EndWithoutSaving => (
                tr("End without saving", "Завершить без сохранения"),
                Role::Destructive,
            ),
            _ => (tr("Save and end", "Сохранить и завершить"), Role::Primary),
        };
        let back = tr("Keep meeting running", "Не завершать");
        let saves = commit != EndChoice::EndWithoutSaving;
        let (words, keys) = footer_fit(
            f32::from(width) - 2.0 * PANEL_INSET,
            16.0 * scale,
            back,
            outcome,
        );
        let mut keep = if words {
            kit::button("end-cancel", back)
        } else {
            kit::icon_button("end-cancel", Icon::ChevronLeft)
        }
        .role(Role::Quiet)
        .build(theme)
        // Its words start under the page's words.
        .ml(px((-9.0 * scale).max(-14.0)))
        .relative()
        .on_click(self.end_send(revision, EndChoice::Cancel))
        .when_some(accessibility, |button, frame| {
            button.child(frame.end_choice_marker(back, None, revision, EndChoice::Cancel))
        });
        if !words {
            keep = keep.tooltip(kit::tooltip(theme, back));
        }
        footer.child(keep).child(div().flex_1()).child(
            kit::button("end-commit", outcome)
                .role(role)
                .size(Size::Large)
                .shortcut_when((saves && keys).then_some("↩"))
                .build(theme)
                .relative()
                .on_click(self.end_send(revision, commit))
                .when_some(accessibility, |button, frame| {
                    button.child(frame.end_choice_marker(outcome, None, revision, commit))
                }),
        )
    }

    /// "Saved to Documents" after a successful save, with Show in Finder
    /// and Dismiss. Shown only between meetings, at the top of the Prepare
    /// page.
    pub(crate) fn ended_receipt(
        &self,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Option<AnyElement> {
        let receipt = self
            .ending
            .receipt
            .as_ref()
            .filter(|_| !self.session_running)?;
        let theme = theme();
        let tr = |english, russian| text(language, english, russian);
        let (title, saved) = receipt_words(&receipt.document, &receipt.path, language);
        let spoken = format!(
            "{} · {}. {saved}",
            tr("Meeting ended", "Встреча завершена"),
            length_in_words(receipt.seconds, language == MeetingLanguage::Russian),
        );
        let id = receipt.id;
        let show = tr("Show in Finder", "Показать в Finder");
        let dismiss = tr("Dismiss", "Закрыть");
        let reveal = kit::button("end-show-saved", show)
            .role(Role::Quiet)
            .size(Size::Small)
            .icon(Icon::Folder)
            .build(theme)
            .relative()
            .on_click(self.end_send(id, EndChoice::ShowSaved))
            .when_some(accessibility, |button, frame| {
                button.child(frame.end_choice_marker(show, None, id, EndChoice::ShowSaved))
            });
        let close = kit::icon_button("end-dismiss-saved", Icon::Close)
            .size(Size::Small)
            .build(theme)
            .tooltip(kit::tooltip(theme, dismiss))
            .relative()
            .on_click(self.end_send(id, EndChoice::DismissSaved))
            .when_some(accessibility, |button, frame| {
                button.child(frame.end_choice_marker(dismiss, None, id, EndChoice::DismissSaved))
            });
        Some(
            PageMessage {
                tone: Tone::Success,
                title: title.into(),
                body: None,
                fixes: vec![reveal.into_any_element()],
                dismiss: Some(close.into_any_element()),
            }
            .line(theme)
            // It stands on the page, which is that much further in already.
            .px_0()
            .id("end-receipt")
            .tooltip(kit::tooltip(theme, receipt.path.clone()))
            .relative()
            .when_some(accessibility, |line, frame| {
                line.child(frame.marker(Target::EndReceipt, spoken.clone(), Some(spoken)))
            })
            .into_any_element(),
        )
    }
}

/// What the receipt calls the saved document.
fn saved_words(document: &ExportDocument, language: MeetingLanguage) -> &'static str {
    match document {
        ExportDocument::Transcript => text(language, "Transcript saved", "Транскрипт сохранён"),
        ExportDocument::TranscriptWithSummary { .. } => text(
            language,
            "Transcript and summary saved",
            "Транскрипт и итоги сохранены",
        ),
        ExportDocument::Summary { .. } => text(language, "Summary saved", "Итоги сохранены"),
    }
}

/// What was saved and where: the folder for the line, and the file's name as
/// well for VoiceOver and the tooltip.
fn receipt_words(
    document: &ExportDocument,
    path: &str,
    language: MeetingLanguage,
) -> (String, String) {
    let saved = saved_words(document, language);
    let path = std::path::Path::new(path);
    let part = |part: Option<&std::ffi::OsStr>| {
        part.map(|part| part.to_string_lossy().into_owned())
            .filter(|part| !part.is_empty())
    };
    let name = part(path.file_name()).unwrap_or_else(|| path.to_string_lossy().into_owned());
    let folder = part(path.parent().and_then(|folder| folder.file_name()));
    let line = match (folder, language) {
        (Some(folder), MeetingLanguage::Russian) => format!("{saved} в папку «{folder}»"),
        (Some(folder), _) => format!("{saved} to {folder}"),
        (None, _) => saved.to_owned(),
    };
    let spoken = format!("{line}: {name}");
    (line, spoken)
}

/// Whether the footer has room for the words of the way back, and for the
/// Return key on the outcome.
fn footer_fit(content: f32, rem: f32, back: &str, outcome: &str) -> (bool, bool) {
    let back = small_button_width(back, false, rem) + 0.375 * rem;
    // The outcome is set in the semibold heading size.
    let outcome = 2.25 * rem + text_width(outcome, rem) * 1.03 * 0.9375 / 0.875;
    let keys = space::S + keycap_width("↩", rem);
    let gap = 2.0 * space::L;
    if back + outcome + keys + gap <= content {
        (true, true)
    } else if back + outcome + gap <= content {
        (true, false)
    } else {
        (false, 1.875 * rem + outcome + keys + gap <= content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_mac_host::protocol::{SessionStatus, SummaryExport};

    fn ending_panel() -> PanelView {
        let meeting = Uuid::new_v4().to_string();
        super::super::tests::active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(meeting.clone()),
            transcript_export_id: Some(meeting),
            elapsed_seconds: 2530,
            ..Default::default()
        })
    }

    fn revision(view: &PanelView) -> Uuid {
        view.end_confirmation
            .as_ref()
            .and_then(EndConfirmation::back_revision)
            .expect("the choices are shown")
    }

    #[test]
    fn the_outcome_button_follows_the_choice_and_stale_outcomes_are_ignored() {
        let mut view = ending_panel();
        view.confirm_end();
        assert_eq!(view.end_keep(), EndKeep::Transcript);
        let sheet = revision(&view);
        assert_eq!(
            view.end_commit(),
            EndChoice::SaveTranscript(TranscriptExportFormat::Markdown)
        );
        assert!(view
            .choose_end(sheet, EndChoice::Format(TranscriptExportFormat::Text))
            .is_some());
        // The summary is not available yet, so it cannot be chosen.
        assert!(view
            .choose_end(sheet, EndChoice::Keep(EndKeep::Summary))
            .is_none());
        assert!(view
            .choose_end(sheet, EndChoice::Keep(EndKeep::Nothing))
            .is_some());
        // A retained Save button for the previous choice does nothing.
        assert!(view
            .choose_end(
                sheet,
                EndChoice::SaveTranscript(TranscriptExportFormat::Text)
            )
            .is_none());
        assert!(matches!(
            view.choose_end(sheet, EndChoice::EndWithoutSaving),
            Some(EndChoiceEffect::End)
        ));
        assert!(view
            .end_confirmation
            .as_ref()
            .unwrap()
            .back_revision()
            .is_none());
    }

    #[test]
    fn a_successful_save_leaves_a_receipt_until_dismissed_or_the_next_meeting() {
        let mut view = ending_panel();
        view.confirm_end();
        let sheet = revision(&view);
        let Some(EndChoiceEffect::ChooseDestination(export)) = view.choose_end(
            sheet,
            EndChoice::SaveTranscript(TranscriptExportFormat::Markdown),
        ) else {
            panic!("saving asks for a destination");
        };
        let saved = TranscriptExport {
            destination: "/Users/test/Documents/Freely transcript.md".into(),
            ..export
        };
        assert!(view.received_destination(sheet, Ok(Some(saved))).is_some());
        view.update_session(false, SessionSnapshot::default());
        let receipt = view.ending.receipt.as_ref().expect("receipt");
        assert_eq!(receipt.seconds, 2530);
        let id = receipt.id;
        assert!(view
            .choose_end(Uuid::new_v4(), EndChoice::DismissSaved)
            .is_none());
        assert!(matches!(
            view.choose_end(id, EndChoice::ShowSaved),
            Some(EndChoiceEffect::Reveal(path)) if path.ends_with("Freely transcript.md")
        ));
        assert!(view.choose_end(id, EndChoice::DismissSaved).is_some());
        assert!(view.ending.receipt.is_none());
    }

    #[test]
    fn a_failed_or_cancelled_end_leaves_no_receipt() {
        let mut view = ending_panel();
        view.confirm_end();
        let sheet = revision(&view);
        assert!(matches!(
            view.choose_end(sheet, EndChoice::Cancel),
            Some(EndChoiceEffect::Cancelled)
        ));
        view.update_session(false, SessionSnapshot::default());
        assert!(view.ending.receipt.is_none());
    }

    fn written_summary(session: &SessionSnapshot) -> SummaryExport {
        SummaryExport {
            session_id: session.diagnostics_session_id.clone().unwrap(),
            answer_id: "summary".into(),
            period_label: "37:10–42:10".into(),
        }
    }

    #[test]
    fn a_summary_that_gets_written_joins_the_transcript_and_never_replaces_it() {
        let mut view = ending_panel();
        view.confirm_end();
        assert_eq!(view.summary_state(), SummaryState::Missing);
        let page = revision(&view);
        assert!(matches!(
            view.choose_end(page, EndChoice::GenerateSummary),
            Some(EndChoiceEffect::GenerateSummary)
        ));
        view.note_answer_request(Some(crate::view::AnswerRequest::Quick(
            freely_mac_host::protocol::MeetingQuickAction::Summary,
        )));
        assert!(view.end_confirmation.is_some());
        assert_eq!(view.summary_state(), SummaryState::Writing);
        // One request at a time, and until it is written the transcript is
        // what a press on Save and end keeps.
        assert!(view.choose_end(page, EndChoice::GenerateSummary).is_none());
        assert_eq!(view.end_keep(), EndKeep::Transcript);

        let mut snapshot = view.session.clone();
        snapshot.answer_controls.displayed = Some([1; 16]);
        snapshot.summary_export = Some(written_summary(&snapshot));
        view.update_session(true, snapshot);
        assert_eq!(
            view.summary_state(),
            SummaryState::Written("37:10–42:10".into())
        );
        assert_eq!(view.end_keep(), EndKeep::Transcript);
        // A press aimed at the page before the summary changes nothing.
        assert!(view
            .choose_end(page, EndChoice::Keep(EndKeep::Nothing))
            .is_none());
        let page = revision(&view);
        assert!(view
            .choose_end(page, EndChoice::Keep(EndKeep::Summary))
            .is_some());
        assert_eq!(
            view.end_commit(),
            EndChoice::SaveSummary(TranscriptExportFormat::Markdown)
        );
        view.choose_end(page, EndChoice::Keep(EndKeep::Transcript))
            .unwrap();
        // One file holds both, and names the summary it was promised with.
        let commit = view.end_commit();
        let Some(EndChoiceEffect::ChooseDestination(export)) = view.choose_end(page, commit) else {
            panic!("saving asks for a destination");
        };
        assert_eq!(
            export.document,
            ExportDocument::TranscriptWithSummary {
                answer_id: "summary".into()
            }
        );
        // The request ends with the meeting.
        view.update_session(false, SessionSnapshot::default());
        assert!(!view.ending.asked_summary);
    }

    #[test]
    fn a_summary_from_the_middle_of_the_call_is_kept_until_a_new_one_is_written() {
        let mut view = ending_panel();
        let mut snapshot = view.session.clone();
        snapshot.summary_export = Some(SummaryExport {
            period_label: "05:00–10:00".into(),
            ..written_summary(&snapshot)
        });
        snapshot.answer_controls.displayed = Some([1; 16]);
        snapshot.answer = "A newer hint".into();
        view.update_session(true, snapshot);
        view.confirm_end();
        assert_eq!(
            view.summary_state(),
            SummaryState::Older("05:00–10:00".into())
        );
        let page = revision(&view);
        assert!(matches!(
            view.choose_end(page, EndChoice::GenerateSummary),
            Some(EndChoiceEffect::GenerateSummary)
        ));
        view.note_answer_request(Some(crate::view::AnswerRequest::Quick(
            freely_mac_host::protocol::MeetingQuickAction::Summary,
        )));
        assert_eq!(view.summary_state(), SummaryState::Writing);
        // The older one can still be saved meanwhile.
        assert!(view.keep_available(EndKeep::Summary));
        // The new one is written, here behind a pinned answer.
        let mut snapshot = view.session.clone();
        snapshot.answer_controls.frozen = true;
        snapshot.answer_controls.stop = Some([2; 16]);
        view.update_session(true, snapshot.clone());
        assert_eq!(view.summary_state(), SummaryState::Writing);
        snapshot.answer_controls.stop = None;
        snapshot.summary_export = Some(written_summary(&snapshot));
        view.update_session(true, snapshot);
        assert_eq!(
            view.summary_state(),
            SummaryState::Written("37:10–42:10".into())
        );
        // Clearing it in the meeting takes it out of the file again.
        let mut snapshot = view.session.clone();
        snapshot.summary_export = None;
        view.update_session(true, snapshot);
        assert_eq!(view.summary_state(), SummaryState::Missing);
        let commit = view.end_commit();
        let page = revision(&view);
        let Some(EndChoiceEffect::ChooseDestination(export)) = view.choose_end(page, commit) else {
            panic!("saving asks for a destination");
        };
        assert_eq!(export.document, ExportDocument::Transcript);
    }

    #[test]
    fn the_page_never_promises_a_choice_that_was_already_made() {
        let mut view = ending_panel();
        view.confirm_end();
        let says = |view: &PanelView| {
            let state = view.end_confirmation.as_ref().unwrap();
            view.end_consequence(state, view.end_keep(), MeetingLanguage::English)
        };
        let next = says(&view).unwrap();
        assert!(next.starts_with("Next you choose where to save the file."));
        let page = revision(&view);
        view.choose_end(
            page,
            EndChoice::SaveTranscript(TranscriptExportFormat::Markdown),
        )
        .unwrap();
        assert_eq!(
            says(&view),
            Some("The meeting ends only after the file is saved.")
        );
        view.end_confirmation = Some(EndConfirmation::Ending);
        assert_eq!(says(&view), None);
    }

    #[test]
    fn a_summary_that_failed_says_why_and_can_be_tried_again() {
        let mut view = ending_panel();
        view.confirm_end();
        // An older refusal has nothing to do with the summary.
        view.session.error =
            Some("There is not enough finalized conversation for this action yet.".into());
        assert_eq!(view.summary_state(), SummaryState::Missing);
        let page = revision(&view);
        view.choose_end(page, EndChoice::GenerateSummary).unwrap();
        assert!(matches!(view.summary_state(), SummaryState::Failed(_)));
        assert!(matches!(
            view.choose_end(page, EndChoice::GenerateSummary),
            Some(EndChoiceEffect::GenerateSummary)
        ));
    }

    #[test]
    fn a_summary_that_cannot_be_written_names_the_reason() {
        let mut view = ending_panel();
        view.confirm_end();
        let unavailable =
            |view: &PanelView| matches!(view.summary_state(), SummaryState::Unavailable(..));
        view.session.status = SessionStatus::Paused;
        assert_eq!(
            unavailable(&view),
            !view.session.status.accepts_questions(),
            "a pause blocks a summary only while it blocks questions"
        );
        view.session.status = SessionStatus::Running;
        view.session.transcript_export_id = None;
        assert!(unavailable(&view));
        view.session.transcript_export_id = Some("transcript".into());
        view.session.transcription_only = true;
        assert!(unavailable(&view));
        assert!(view
            .choose_end(revision(&view), EndChoice::GenerateSummary)
            .is_none());
    }

    #[test]
    fn the_page_never_suggests_to_lose_what_can_be_kept() {
        let mut view = ending_panel();
        view.session.transcript_export_id = None;
        view.confirm_end();
        // Nothing was said: ending deletes nothing, so nothing warns.
        assert_eq!(view.end_keep(), EndKeep::Nothing);
        assert!(view.nothing_to_keep());
        view.session.answer = "An answer".into();
        assert!(!view.nothing_to_keep());
        // The first words arrive while the page is open.
        let mut snapshot = view.session.clone();
        snapshot.transcript_export_id = Some("transcript".into());
        snapshot.summary_export = Some(written_summary(&snapshot));
        view.update_session(true, snapshot);
        assert_eq!(view.end_keep(), EndKeep::Transcript);
        // A chosen summary that a newer answer replaces falls back to the
        // transcript, never to nothing.
        let page = revision(&view);
        view.choose_end(page, EndChoice::Keep(EndKeep::Summary))
            .unwrap();
        assert_eq!(view.end_keep(), EndKeep::Summary);
        let mut snapshot = view.session.clone();
        snapshot.summary_export = None;
        view.update_session(true, snapshot);
        assert_eq!(view.end_keep(), EndKeep::Transcript);
        // Only the person's own choice deletes.
        let page = revision(&view);
        view.choose_end(page, EndChoice::Keep(EndKeep::Nothing))
            .unwrap();
        assert_eq!(view.end_commit(), EndChoice::EndWithoutSaving);
    }

    #[test]
    fn a_failed_save_keeps_the_meeting_and_the_choice() {
        for error in [
            TranscriptExportError::Unavailable,
            TranscriptExportError::Destination,
            TranscriptExportError::ManagedDestination,
            TranscriptExportError::WriteFailed,
        ] {
            let mut view = ending_panel();
            view.confirm_end();
            let page = revision(&view);
            view.choose_end(page, EndChoice::Format(TranscriptExportFormat::Text));
            view.choose_end(
                page,
                EndChoice::SaveTranscript(TranscriptExportFormat::Text),
            )
            .unwrap();
            assert!(view.received_destination(page, Err(error)).is_none());
            assert!(view.session_running);
            assert_eq!(
                view.end_commit(),
                EndChoice::SaveTranscript(TranscriptExportFormat::Text)
            );
            let Some(EndConfirmation::Confirm {
                error: Some(error), ..
            }) = &view.end_confirmation
            else {
                panic!("the page shows what went wrong");
            };
            for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
                assert!(view.save_problem(error, language).ends_with('.'));
            }
        }
    }

    #[test]
    fn a_receipt_names_the_folder_and_the_file() {
        assert_eq!(
            receipt_words(
                &ExportDocument::Transcript,
                "/Users/test/Documents/Call.md",
                MeetingLanguage::English
            ),
            (
                "Transcript saved to Documents".into(),
                "Transcript saved to Documents: Call.md".into()
            )
        );
        let summary = ExportDocument::Summary {
            answer_id: "summary".into(),
        };
        assert_eq!(
            receipt_words(&summary, "/Call.md", MeetingLanguage::Russian),
            ("Итоги сохранены".into(), "Итоги сохранены: Call.md".into())
        );
    }

    #[test]
    fn the_footer_gives_up_the_keycap_and_then_the_words_of_the_way_back() {
        let en = ("Keep meeting running", "Save and end");
        let ru = ("Не завершать", "Сохранить и завершить");
        for (back, outcome) in [en, ru] {
            assert_eq!(footer_fit(688., 16., back, outcome), (true, true));
            assert!(footer_fit(488., 16., back, outcome).0);
            assert!(!footer_fit(488., 32., back, outcome).0);
        }
    }
}

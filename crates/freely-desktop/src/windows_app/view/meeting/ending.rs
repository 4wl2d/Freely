//! The End page: a picture of the whole call, what to keep of it, and in the
//! water the way back and the one button that names the outcome. Choosing
//! never ends the meeting by itself.
use super::fill::{late, Parts};
use super::{text_rows, Page};
use crate::windows_app::accessibility::{end_control, Frame, Target};
use crate::windows_app::meeting_layout::{EndCopy, Step};
use crate::windows_app::view::controls::activate;
use crate::windows_app::view::page::{self, Screen};
use crate::windows_app::{LiveMeeting, MeetingFile};
use freely_desktop::ending::{answers_in_words, covers_meeting, length_in_words, SummaryState};
use freely_desktop::horizon;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role, Size};
use freely_desktop::page::{words_width, PANEL_INSET, ROW_REACH};
use freely_desktop::theme::{radius, space, text};
use gpui::{div, prelude::*, px, rems, rgb, AnyElement, Div, Stateful, Window};

/// How the page uses the window.
#[derive(Clone, Copy)]
struct Fit {
    /// A small window or large text: rows move together, and the picture
    /// stands beside the facts.
    close: bool,
    /// So low that the length of the call would push a choice out of sight.
    bare: bool,
    /// Too narrow for its text, or too low for all of it: the choices say
    /// themselves what they are about and come first, and what stands side by
    /// side goes underneath.
    narrow: bool,
    /// The picture of the call stands beside its facts instead of under
    /// them, and leaves the sentence under the choices in sight.
    beside: bool,
    /// The words about the cloud have room beside the length of the call.
    /// Without it they stand under the choices, which come first.
    cloud_beside: bool,
    /// The gap between the facts and the choices, and between two choices.
    gaps: [f32; 2],
}

/// The height of a line of the choices where they stand close, in rems.
const CLOSE: f32 = 1.125;

/// Whether a small button with an icon and `words` fits beside a choice whose
/// own words take `least`, in a row of `room` points.
fn stands_beside(room: f32, rem: f32, least: f32, words: f32) -> bool {
    // The mark of the row, its padding and gaps, and those of the button.
    let row = rem + space::M + 2. + 2. * ROW_REACH + space::M;
    let button = 2.25 * rem + space::S + 2. + ROW_REACH;
    row + least + button + words <= room
}

/// Where the sound goes while it leaves this PC: beside the length of the
/// call, on a line of its own, and where that is too long.
const CLOUD: [(&str, &str); 3] = [
    (
        "audio goes to the cloud until the meeting ends",
        "звук отправляется в облако до конца встречи",
    ),
    (
        "Audio goes to the cloud until the meeting ends",
        "Звук отправляется в облако до конца встречи",
    ),
    ("Audio goes to the cloud", "Звук уходит в облако"),
];

/// The transcript in one file with the summary, where each choice says what
/// it saves.
const BOTH: (&str, &str) = (
    "Save transcript and summary",
    "Сохранить транскрипт и итоги",
);

/// The same where that is too long.
const BOTH_SHORT: &str = "Сохранить всё в файл";

/// What ending does now, as the button's target and words. The words name
/// the outcome: only the one that loses something is a red button.
fn outcome(live: &LiveMeeting, copy: EndCopy) -> (Target, (&'static str, &'static str), Role) {
    let markdown = !live.view.end_plain_text;
    let save = ("Save and end", "Сохранить и завершить");
    let saves = |target| (target, save, Role::Primary);
    match (copy, markdown) {
        (EndCopy::Nothing, _) if live.nothing_to_keep() => (
            Target::EndWithoutSaving,
            ("End meeting", "Завершить встречу"),
            Role::Primary,
        ),
        (EndCopy::Nothing, _) => (
            Target::EndWithoutSaving,
            ("End without saving", "Завершить без сохранения"),
            Role::Destructive,
        ),
        (EndCopy::Transcript, true) => saves(Target::EndSaveTranscriptMarkdown),
        (EndCopy::Transcript, false) => saves(Target::EndSaveTranscriptText),
        (EndCopy::Summary, true) => saves(Target::EndSaveSummaryMarkdown),
        (EndCopy::Summary, false) => saves(Target::EndSaveSummaryText),
    }
}

impl LiveMeeting {
    /// What the page keeps now, and whether there is a summary to keep.
    fn kept(&self) -> (EndCopy, bool) {
        let transcript = self.can_export(MeetingFile::Transcript);
        let summary = self.can_export(MeetingFile::Summary);
        (self.view.end_copy(transcript), summary)
    }
}

impl Page<'_> {
    pub(super) fn ending(self, parts: &Parts) -> Screen {
        let live = self.live;
        let style = self.style;
        let theme = style.theme;
        let (copy, summary) = live.kept();
        let title = style.t("End this meeting?", "Завершить эту встречу?");
        // With very large text the Russian question needs a second line, which
        // would take the first choice out of sight.
        let short = if style.russian() && self.room.width < 200. {
            "Завершить?"
        } else {
            title
        };
        let body = div().child(late(parts.clone(), |page, window| page.end_body(window)));
        let marker = self
            .frame
            .map(|frame| frame.choice_marker(title.to_owned(), None));
        let screen = Screen::new("end-confirmation", short, body)
            .named(marker)
            .scroll(&live.view.page_scroll);
        if live.saving {
            let saving = style.t("Saving the file…", "Сохраняем файл…");
            let busy = div()
                .id("end-pending")
                .flex()
                .items_center()
                .gap(px(space::M))
                .child(kit::spinner(theme, "end-saving"))
                .child(style.window_feedback(saving, self.frame));
            return screen.other(saving, busy);
        }

        let (target, (en, ru), role) = outcome(live, copy);
        let name = style.t(en, ru);
        // A chosen summary that is not there any more stays chosen. Saving
        // waits and the page says why, instead of choosing something else.
        let replaced = (copy == EndCopy::Summary && !summary).then(|| {
            if live.summary_state() == SummaryState::Writing {
                style.t("The summary is being written.", "Итоги пишутся.")
            } else {
                style.t(
                    "Write the summary first, or choose another copy.",
                    "Сначала напишите итоги или выберите другое.",
                )
            }
        });
        let button = page::primary(("end-primary", target as usize), name)
            .role(role)
            .disabled(replaced.is_some())
            .build(theme);
        let button = match replaced {
            Some(reason) => button.relative().when_some(self.frame, |button, frame| {
                button.child(frame.disabled_marker(target, format!("{name} · {reason}")))
            }),
            None => {
                let button = activate(button, true, self.cx, end_control(live, target));
                self.named(button, target, name)
            }
        };
        // A meeting that broke off does not run any more.
        let stay = if live.broke_off() {
            style.t("Back", "Назад")
        } else {
            style.t("Keep meeting running", "Не завершать")
        };
        let back = page::answer_back("end-continue", stay, theme, |back| {
            let target = Target::ContinueMeeting;
            let back = activate(back, true, self.cx, end_control(live, target));
            self.named(back, target, stay)
        });
        let screen = screen.back(Some(back)).primary(name, button);
        // Enter saves. It never ends a meeting that keeps nothing.
        let screen = if target == Target::EndWithoutSaving {
            screen
        } else {
            let saves = replaced.is_none().then(|| end_control(live, target));
            screen.enter(saves).keycap()
        };
        match replaced {
            Some(reason) => screen.reason(reason, None::<AnyElement>),
            None => screen,
        }
    }

    fn end_body(self, window: &mut Window) -> Div {
        // At its narrowest the picture has a line of its own, and all three
        // choices stay in sight.
        let small = self.room.width < 480. && self.room.height < 560.;
        let close = self.room.tight() || self.room.scale > 1.25 || small;
        // Rows with an outline of their own are taller, and in a small window
        // the format takes a line of its own above them.
        let outlined =
            self.style.theme.contrast && self.room.width < 520. && self.room.height < 370.;
        let low = self.room.low() || outlined;
        let fit = Fit {
            close,
            bare: self.room.height < 260.,
            narrow: self.room.narrow() || low,
            beside: close || self.room.height < 480.,
            cloud_beside: !self.room.narrow() && !low && self.room.width >= 520.,
            // The smallest window has just enough room for all three.
            gaps: match (low, close) {
                (true, _) => [space::XS, 0.],
                (false, true) => [space::M, space::XXS],
                (false, false) => [space::L, space::XXS],
            },
        };
        let failed = self
            .view
            .desktop
            .as_ref()
            .is_some_and(|desktop| desktop.failure().is_some());
        let (copy, summary) = self.live.kept();
        page::stack()
            .gap(px(fit.gaps[0]))
            .children(self.call_facts(fit, failed))
            .child(self.keeps(copy, summary, fit, window))
    }

    /// A few words with the sign of the cloud.
    fn cloud_line(self, words: &'static str) -> Div {
        div()
            .flex()
            .min_w_0()
            .items_center()
            .gap(px(space::XS))
            .text_size(text::body())
            .text_color(rgb(self.style.theme.palette.muted))
            .child(icon_sized(Icon::Cloud, rems(0.875)).flex_none())
            .child(div().min_w_0().child(words))
    }

    /// The length of the call, its answers and a picture of who spoke when.
    /// What went wrong with a save takes the picture's place.
    fn call_facts(self, fit: Fit, failed: bool) -> Option<Div> {
        let live = self.live;
        let style = self.style;
        let theme = style.theme;
        let p = theme.palette;
        let length = length_in_words(live.elapsed(), style.russian());
        let answers =
            (live.view.answers > 0).then(|| answers_in_words(live.view.answers, style.russian()));
        let spoken = match &answers {
            Some(answers) => format!("{length} · {answers}"),
            None => length.clone(),
        };
        if fit.bare {
            return None;
        }
        let cloud = (fit.cloud_beside && live.can_revoke_cloud_speech())
            .then(|| style.t(CLOUD[0].0, CLOUD[0].1));
        let spoken = match cloud {
            Some(cloud) => format!("{spoken} · {cloud}"),
            None => spoken,
        };
        let counts = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap(px(space::S))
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
        let facts = match cloud {
            Some(cloud) => counts.child("·").child(self.cloud_line(cloud)),
            None => counts,
        };
        let facts = facts
            .relative()
            .text_size(text::body())
            .text_color(rgb(p.muted))
            .when_some(self.frame, |facts, frame| {
                facts.child(frame.choice_marker(spoken, None))
            });
        let scale = self.room.scale;
        let picture = |height: f32| horizon::call(theme, &live.view.trace, height * scale);
        // The words about the cloud leave a picture no room in less.
        let wide = cloud.is_none() || self.room.width >= 620.;
        Some(if fit.beside && (failed || !wide || fit.narrow) {
            page::stack().flex_none().child(facts)
        } else if fit.beside {
            // The suns of so low a picture rise a little over it, and the
            // page begins right there.
            let high = if fit.close { 26. } else { 34. };
            let over = (9. - 0.18 * high * scale).max(0.);
            let picture = div().pt(px(over)).child(picture(high));
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(space::L))
                .child(facts.flex_none())
                .child(div().flex_1().min_w_0().child(picture))
        } else {
            let high = if self.room.height < 600. { 48. } else { 64. };
            page::stack()
                // Close under the question.
                .mt(px(-space::S))
                .child(facts)
                .when(!failed, |page| {
                    page.child(div().pt(px(space::M)).child(picture(high)))
                })
        })
    }

    /// The width that a row leaves for its words beside its mark.
    fn row_room(self) -> f32 {
        (self.room.width - 16.) * self.room.scale - 2. * PANEL_INSET - (space::M + 2.)
    }

    /// What to keep, as three plain choices, with the file format beside the
    /// heading and what happens to the rest underneath.
    fn keeps(self, copy: EndCopy, saved: bool, fit: Fit, window: &mut Window) -> Div {
        let live = self.live;
        let style = self.style;
        let theme = style.theme;
        let summary = live.summary_state();
        // One that was written goes into the file, also while a newer one is
        // on its way.
        let written = saved;
        let transcript = live.can_export(MeetingFile::Transcript);
        let title = |short: (&'static str, &'static str), whole: (&'static str, &'static str)| {
            let (en, ru) = if fit.narrow { whole } else { short };
            style.t(en, ru)
        };
        let transcript_detail = if !transcript {
            style.t("Nothing was said yet", "Пока никто ничего не сказал")
        } else if fit.narrow {
            style.t("Everything else is deleted", "Остальное будет удалено")
        } else if written {
            style.t(
                "The summary first, then what Freely heard",
                "Сначала итоги, затем всё, что услышал Freely",
            )
        } else {
            style.t(
                "What Freely heard, with speakers and times",
                "Что услышал Freely: кто говорил и когда",
            )
        };
        let summary_detail = match &summary {
            SummaryState::Written(period) | SummaryState::Older(period) => {
                let whole = covers_meeting(period, live.elapsed());
                let lost = style.t("The transcript is deleted", "Транскрипт будет удалён");
                match (style.russian(), whole) {
                    (_, true) if fit.narrow => lost.to_owned(),
                    // It also says why a new one is offered.
                    (true, false) if fit.narrow => format!("Только за {period}. {lost}"),
                    (false, false) if fit.narrow => format!("Covers only {period}. {lost}"),
                    (true, true) => format!("Готовы, за {period}"),
                    (true, false) => format!("За {period}, не за всю встречу"),
                    (false, true) => format!("Written, covers {period}"),
                    (false, false) => format!("Covers {period}, not the whole meeting"),
                }
            }
            SummaryState::Writing => style
                .t("Writing the last 5 minutes…", "Пишем за последние 5 минут…")
                .to_owned(),
            SummaryState::Failed(_) if written => style
                .t(
                    "The new one wasn't written. Try again in a moment",
                    "Новые не написаны. Повторите чуть позже",
                )
                .to_owned(),
            SummaryState::Failed(_) => style
                .t(
                    "Not written. Try again in a moment",
                    "Не написаны. Повторите чуть позже",
                )
                .to_owned(),
            SummaryState::Missing if fit.narrow => style
                .t("For the last 5 minutes", "За последние 5 минут")
                .to_owned(),
            SummaryState::Missing => style
                .t(
                    "Not written yet. It covers the last 5 minutes",
                    "Пока нет. Будут за последние 5 минут",
                )
                .to_owned(),
            SummaryState::Unavailable(en, ru) => style.t(en, ru).to_owned(),
        };
        let nothing = if live.nothing_to_keep() {
            style.t("There is nothing to delete yet", "Удалять пока нечего")
        } else {
            style.t(
                "Everything from this meeting is deleted",
                "Всё из этой встречи будет удалено",
            )
        };
        // A summary that is written joins the transcript.
        let rows_of = |words, window: &mut Window| text_rows(words, 0, self.row_room(), window);
        let both = if rows_of(BOTH.1, window) <= rows_of(BOTH_SHORT, window) {
            BOTH
        } else {
            (BOTH.0, BOTH_SHORT)
        };
        let [transcript_title, summary_title] = if written {
            [
                title(("Transcript and summary", "Транскрипт и итоги"), both),
                title(
                    ("Summary only", "Только итоги"),
                    ("Save only the summary", "Сохранить только итоги"),
                ),
            ]
        } else {
            [
                title(
                    ("Transcript", "Транскрипт"),
                    ("Save the transcript", "Сохранить транскрипт"),
                ),
                title(
                    ("Summary", "Итоги"),
                    ("Save the summary", "Сохранить итоги"),
                ),
            ]
        };
        let least = words_width(summary_title.into(), text::body(), window).max(words_width(
            summary_detail.clone().into(),
            text::caption(),
            window,
        ));
        let write = self.write_summary(&summary, least, window).map(|write| {
            let edge = if theme.contrast { 1. } else { 0. };
            div()
                .flex()
                .items_center()
                // Beside the first two lines of its row. A low page may end
                // under them, and would cut a button half way down.
                .when(fit.close, |beside| {
                    beside.mt(px(space::XXS + edge)).h(rems(2. * CLOSE))
                })
                .child(page::whole(write))
        });
        let rows = page::rows()
            // Rows with an outline of their own need more air.
            .gap(px(match fit.gaps[1] {
                gap if theme.contrast => gap + space::XXS,
                gap => gap,
            }))
            .child(self.keep(
                (Target::EndKeepTranscript, EndCopy::Transcript),
                transcript_title,
                transcript_detail.to_owned(),
                transcript,
                copy,
                fit,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .when(fit.close, |row| row.items_start())
                    .gap_x(px(space::M))
                    .child(
                        self.keep(
                            (Target::EndKeepSummary, EndCopy::Summary),
                            summary_title,
                            summary_detail,
                            saved,
                            copy,
                            fit,
                        )
                        .flex_1(),
                    )
                    .children(write),
            )
            .child(self.keep(
                (Target::EndKeepNothing, EndCopy::Nothing),
                style.t("Don't save", "Не сохранять"),
                nothing.to_owned(),
                true,
                copy,
                fit,
            ));
        // At large text the choices come first, and the format after them.
        let format = self.format(copy);
        let (beside, after) = if fit.narrow {
            (None, Some(page::whole(format.py(px(space::XS)))))
        } else {
            (Some(format), None)
        };
        let heading = (!fit.narrow).then(|| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x(px(space::L))
                .gap_y(px(space::S))
                .child(kit::heading(
                    theme,
                    style.t("What should Freely save?", "Что сохранить?"),
                ))
                .children(beside)
        });
        let consequence = self.consequence(copy, &summary);
        // Where the sound goes is said on any page. The whole sentence stays
        // in the accessibility name.
        let cloud = (!fit.cloud_beside && live.can_revoke_cloud_speech()).then(|| {
            let [_, whole, short] = CLOUD.map(|(en, ru)| style.t(en, ru));
            let words = if rows_of(whole, window) > 1 {
                short
            } else {
                whole
            };
            let marker = |frame: &Frame| frame.choice_marker(whole.to_owned(), None);
            page::whole(
                self.cloud_line(words)
                    .relative()
                    .children(self.frame.map(marker)),
            )
        });
        page::stack()
            .gap(px(if fit.close { space::XS } else { space::S }))
            .children(heading)
            .child(rows)
            .children(cloud)
            .children(after)
            .child(page::whole(
                kit::help(theme, consequence)
                    .relative()
                    .children(self.frame.map(|frame| {
                        // What is lost is heard as well as read.
                        frame.choice_marker(consequence.to_owned(), None)
                    })),
            ))
    }

    /// What happens to the rest of the meeting.
    fn consequence(self, copy: EndCopy, summary: &SummaryState) -> &'static str {
        let live = self.live;
        let style = self.style;
        if live.saving {
            return style.t(
                "The meeting ends only after the file is saved.",
                "Встреча завершится только после сохранения файла.",
            );
        }
        match copy {
            EndCopy::Nothing if live.nothing_to_keep() && live.broke_off() => {
                style.t("Freely already stopped listening.", "Freely уже не слушает.")
            }
            EndCopy::Nothing if live.nothing_to_keep() => style.t(
                "Freely stops listening when you end the meeting.",
                "После завершения Freely перестанет слушать.",
            ),
            EndCopy::Nothing => style.t(
                "This can't be undone. Freely keeps no copy of its own.",
                "Отменить это нельзя. Своей копии у Freely нет.",
            ),
            EndCopy::Transcript if *summary == SummaryState::Writing => style.t(
                "Ending now stops the summary. Next you choose where to save the file.",
                "Если завершить сейчас, итоги не допишутся. Дальше вы выберете, куда сохранить файл.",
            ),
            EndCopy::Summary => style.t(
                "Next you choose where to save the file. The transcript is deleted.",
                "Дальше вы выберете, куда сохранить файл. Транскрипт будет удалён.",
            ),
            EndCopy::Transcript => style.t(
                "Next you choose where to save the file. Everything else is deleted.",
                "Дальше вы выберете, куда сохранить файл. Остальное будет удалено.",
            ),
        }
    }

    /// One thing to keep, or nothing. What cannot be kept stays with the
    /// reason in full strength, and only its title steps back.
    fn keep(
        self,
        (target, option): (Target, EndCopy),
        title: &'static str,
        detail: String,
        available: bool,
        copy: EndCopy,
        fit: Fit,
    ) -> Stateful<Div> {
        let live = self.live;
        let theme = self.style.theme;
        let p = theme.palette;
        let selected = copy == option;
        let summary = option == EndCopy::Summary;
        // A row of many lines shows its mark with the first of them.
        let tall = self.room.width < 200.;
        let failed = summary && matches!(live.summary_state(), SummaryState::Failed(_));
        let words = |ink: Option<u32>| {
            let under = detail.clone();
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .when(fit.close, |words| words.line_height(rems(CLOSE)))
                .child(page::lines(text::body(), move || {
                    kit::row_title(theme, title)
                        .when_some(ink, |title, ink| title.text_color(rgb(ink)))
                }))
                .child(page::lines(text::caption(), move || {
                    kit::row_detail(theme, under.clone())
                        .when(failed, |line| line.text_color(rgb(p.warning)))
                }))
        };
        // An unavailable copy names its reason, as the row shows it, and an
        // available one has its small print as help. The selection is the
        // radio's state, so choosing keeps every name.
        let (name, help) = if available {
            (title.to_owned(), Some(detail.clone()))
        } else {
            (format!("{title} · {detail}"), None)
        };
        let row = if available {
            let row = kit::choice_row(
                theme,
                ("end-copy", option as usize),
                Mark::Radio,
                selected,
                live.saving,
            )
            .when(tall, |row| row.items_start())
            .child(words(None));
            activate(row, !live.saving, self.cx, end_control(live, target))
        } else {
            let mark = if summary && live.summary_state() == SummaryState::Writing {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(rems(1.))
                    .child(kit::spinner(theme, "end-summary-writing"))
            } else {
                kit::choice_mark_off(theme, Mark::Radio, selected)
            };
            // The same measures as an available row.
            div()
                .id(("end-copy", option as usize))
                .flex()
                .items_center()
                .when(tall, |row| row.items_start())
                .gap(px(space::M + 2.))
                .min_h(Size::Regular.height())
                .px(px(ROW_REACH))
                .py(px(space::S))
                .rounded(px(radius::CONTROL))
                .when(theme.contrast, |row| {
                    row.border_1().border_color(theme.hairline())
                })
                .text_size(text::body())
                .child(mark)
                .child(words(Some(if theme.system_colors {
                    p.disabled
                } else {
                    p.muted
                })))
        };
        row.relative()
            .child(page::row_bounds())
            .when(fit.close, |row| row.py(px(space::XXS)))
            .when_some(self.frame, |row, frame| {
                row.child(frame.explained_row_marker(target, name, help, Mark::Radio, selected))
            })
    }

    /// "Write it now" beside a summary that does not exist yet, or a new one
    /// beside a summary from the middle of the call. It is an icon where its
    /// words would take the room of the row's own, `least` points.
    fn write_summary(
        self,
        summary: &SummaryState,
        least: f32,
        window: &mut Window,
    ) -> Option<Stateful<Div>> {
        let (label, glyph) = match summary {
            _ if self.live.saving => return None,
            SummaryState::Missing => (
                self.style.t("Write it now", "Написать сейчас"),
                Icon::Summary,
            ),
            SummaryState::Older(_) => (
                self.style.t("Write a new one", "Написать новые"),
                Icon::Summary,
            ),
            SummaryState::Failed(_) => (self.style.t("Try again", "Повторить"), Icon::Retry),
            _ => return None,
        };
        let theme = self.style.theme;
        let words = words_width(label.into(), text::body(), window);
        let room = f32::from(window.viewport_size().width) - 2. * PANEL_INSET;
        let button = if stands_beside(room, 16. * self.room.scale, least, words) {
            kit::button("end-write-summary", label)
                .icon(glyph)
                .role(Role::Insight)
                .size(Size::Small)
                .build(theme)
        } else {
            kit::icon_button("end-write-summary", glyph)
                .role(Role::Insight)
                .size(Size::Small)
                .build(theme)
                .tooltip(kit::tooltip(theme, label))
        };
        Some(
            self.step(button, label, Step::WriteSummary)
                .mr(px(ROW_REACH)),
        )
    }

    /// The file format. It stays in place, disabled, while nothing is kept.
    fn format(self, copy: EndCopy) -> Div {
        let live = self.live;
        let style = self.style;
        let theme = style.theme;
        let usable = copy != EndCopy::Nothing && !live.saving;
        let segment = |target, id: &'static str, label: &'static str, on: bool| {
            let segment = kit::segment_state(theme, id, label, on, !usable);
            activate(segment, usable, self.cx, end_control(live, target))
                .relative()
                .when_some(self.frame, |segment, frame| {
                    segment.child(frame.row_marker(target, label.to_owned(), Mark::Radio, on))
                })
        };
        let markdown = !live.view.end_plain_text;
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_x(px(space::M))
            .gap_y(px(space::XS))
            .child(kit::help(theme, style.t("Save as", "Формат")))
            .child(
                kit::segmented(theme)
                    .max_w_full()
                    .flex_wrap()
                    .child(segment(
                        Target::EndFormatMarkdown,
                        "end-format-markdown",
                        "Markdown",
                        markdown,
                    ))
                    .child(segment(
                        Target::EndFormatText,
                        "end-format-text",
                        style.t("Plain text", "Обычный текст"),
                        !markdown,
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_button_beside_a_choice_never_squeezes_its_words() {
        // The words as wide as they are at 100%: English and Russian.
        let [english, russian] = [[126., 82.], [138., 112.]];
        let fits = |width: f32, scale: f32, [least, words]: [f32; 2]| {
            stands_beside(width - 32., 16. * scale, least * scale, words * scale)
        };
        assert!(fits(360., 1., english));
        assert!(!fits(360., 1., russian));
        assert!(!fits(360., 1.5, russian));
        assert!(fits(520., 1., russian));
        assert!(!fits(520., 1.5, russian));
        assert!(fits(640., 1.5, russian));
    }
}

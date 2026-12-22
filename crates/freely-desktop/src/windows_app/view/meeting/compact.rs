//! The compact strip: a small instrument for the length of a call. One row
//! of controls that keep their places, and under it one line that says what
//! matters most right now. The voices run along the waterline underneath.
mod line;

use super::bind::Reason;
use super::composer::STOP;
use super::fill::{late, Parts};
use super::footer::{CloudWords, EndWords};
use super::reading::speaker;
use super::{actions, Page};
use crate::windows_app::accessibility::{Choice, Frame, Target};
use crate::windows_app::meeting_layout::{LineOwner, Step};
use crate::windows_app::view::appearance::hint_label;
use crate::windows_app::view::page;
use crate::windows_app::view::style::Style;
use crate::windows_app::SetupWindow;
use freely_core::AudioSource;
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::answer_text::first_sentence;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::page::text_lines::cut;
use freely_desktop::page::words_width;
use freely_desktop::quick_actions;
use freely_desktop::theme::{space, text, Tone};
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, FontWeight, Stateful, Window};
use line::{first_words, newest_words, short_message, Close, Fix, StripLine, Words, Written};

/// Between controls that belong together.
const TIGHT: f32 = space::XXS;
/// The hairline that sets End apart, with the room around it.
const FENCE: f32 = 2. * space::S + 1.;
/// The heights of the row of controls and of the line, in ems.
const ROW: f32 = 1.625;
const LINE: f32 = 1.375;
/// The inset of the strip, as its frame draws it.
const EDGE: f32 = space::M;

/// The controls of the strip.
pub(in crate::windows_app::view) fn compact(
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    div().child(late(parts(frame, style, cx), |page, window| {
        page.strip_controls(window)
    }))
}

/// The line under them.
pub(in crate::windows_app::view) fn render_compact_meeting(
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    div().child(late(parts(frame, style, cx), |page, window| {
        page.draw_line(page.live.strip_line(page), window)
    }))
}

fn parts(frame: Option<&Frame>, style: Style, cx: &Context<SetupWindow>) -> Parts {
    Parts {
        view: cx.entity(),
        frame: frame.cloned(),
        style,
    }
}

/// What the row of controls has room for.
#[derive(Clone, Copy, Debug, PartialEq)]
struct StripFit {
    /// The mark before the state.
    mark: bool,
    /// The state in its short words.
    short: bool,
    /// The state in words at all. The sign of a problem stays, and the line
    /// under the row explains it.
    word: bool,
    clock: bool,
    /// The word on Hint and Stop.
    hint: bool,
    /// The word on Resume, the one filled button of a paused strip.
    resume: bool,
    /// The word beside the icon that says others see something.
    presenting: bool,
    actions: bool,
    /// The two sides of the call.
    sources: bool,
    /// Between the groups of controls, in points.
    apart: f32,
}

/// What the row has to show, in points on screen.
struct StripWidths {
    rem: f32,
    /// The mark with the gap after it. A problem has an icon of its own.
    mark: f32,
    /// The state in its long and its short words.
    state: [f32; 2],
    /// The sign of a problem before them.
    alert: Option<f32>,
    clock: f32,
    /// Hint or Stop with its word, unless there is nothing to ask.
    ask: Option<f32>,
    presenting: Option<f32>,
    /// Resume with its word while the meeting is paused.
    resume: Option<f32>,
    /// The icons beside each other: Pause, the two sides, and the marks for
    /// cloud audio and screen context.
    icons: usize,
}

impl StripWidths {
    /// The width of a row that says and offers this much.
    fn needs(&self, fit: &StripFit) -> f32 {
        let icon = ROW * self.rem;
        let mark = if fit.mark { self.mark } else { 0. };
        let state = if fit.word {
            mark + self.state[usize::from(fit.short)]
        } else {
            self.alert.unwrap_or(0.)
        };
        let clock = if fit.clock { space::M + self.clock } else { 0. };
        let transport = match self.resume {
            Some(resume) if fit.resume => resume + space::XS - icon,
            _ => 0.,
        };
        let icons = self.icons - if fit.sources { 0 } else { 2 };
        let sources = transport + (icons as f32 * (icon + TIGHT) - TIGHT).max(0.);
        let presenting = self.presenting.map_or(0., |wide| {
            fit.apart + if fit.presenting { wide } else { icon }
        });
        let ask = self
            .ask
            .map_or(0., |wide| fit.apart + if fit.hint { wide } else { icon });
        // Privacy, Actions and Expand, then End behind its line.
        let actions = if fit.actions { icon + TIGHT } else { 0. };
        let tools = 3. * icon + actions + TIGHT + FENCE;
        state + clock + fit.apart + sources + presenting + ask + fit.apart + tools
    }
}

/// The mark goes first. The state says less before Hint gives up its word,
/// and the clock goes last. The gaps close before any word leaves. A window
/// that is too small for the icons as well keeps those that nothing else
/// tells or does: the panel has the rest, so Expand never leaves, and End
/// neither.
fn fit_strip(room: f32, widths: &StripWidths) -> StripFit {
    let fit = |short, clock, hint, resume, presenting| StripFit {
        mark: false,
        short,
        word: true,
        clock,
        hint,
        resume,
        presenting,
        actions: true,
        sources: true,
        apart: space::L,
    };
    let icons = fit(true, false, false, false, false);
    // A problem has its sign. Any other state is told by the word alone, which
    // goes after everything that the panel has as well.
    let signed = StripFit {
        word: widths.alert.is_none(),
        ..icons
    };
    let no_actions = StripFit {
        actions: false,
        ..signed
    };
    let no_sources = StripFit {
        sources: false,
        ..no_actions
    };
    let least = StripFit {
        word: false,
        ..no_sources
    };
    let whole = fit(false, true, true, true, true);
    [
        StripFit {
            mark: true,
            ..whole
        },
        whole,
        fit(false, true, true, true, false),
        fit(true, true, true, true, false),
        fit(true, true, false, true, false),
        // The time stands still while the word is what a person looks for.
        fit(true, widths.resume.is_none(), false, true, false),
        fit(true, true, false, false, false),
        icons,
        signed,
        no_actions,
        no_sources,
        least,
    ]
    .into_iter()
    .flat_map(|wide| [space::L, space::M, space::S].map(|apart| StripFit { apart, ..wide }))
    .find(|fit| widths.needs(fit) <= room)
    .unwrap_or(StripFit {
        apart: space::S,
        ..least
    })
}

fn icon_glyph(icon: Icon, color: u32) -> impl IntoElement {
    icon_sized(icon, rems(1.))
        .flex_none()
        .text_color(rgb(color))
}

/// A button in the line is as tall as the line, so it stays clear of the
/// voices.
fn in_line(button: Stateful<Div>) -> Stateful<Div> {
    button.min_h(rems(LINE)).h(rems(LINE))
}

/// One without words is as wide as the buttons in the row, so their middles
/// line up.
fn square(button: Stateful<Div>) -> Stateful<Div> {
    in_line(button).w(rems(ROW))
}

/// The width of a small button with an icon and a word of this width.
fn button_width(word: f32, rem: f32) -> f32 {
    (2. * 0.625 + 0.875) * rem + space::S + word + 2.
}

impl Page<'_> {
    fn rem(self) -> f32 {
        16. * self.room.scale
    }

    /// The width of the strip between its edges. Words on the open sky start
    /// four points further in.
    fn strip_width(self) -> f32 {
        self.room.width * self.room.scale - 2. * EDGE - space::XS
    }

    fn strip_word(self, word: &str, window: &mut Window) -> f32 {
        button_width(
            words_width(word.to_owned().into(), text::body(), window),
            self.rem(),
        )
    }

    fn strip_controls(self, window: &mut Window) -> Div {
        let live = self.live;
        let style = self.style;
        let theme = style.theme;
        let p = theme.palette;
        let rem = self.rem();
        let paused = live.waits_for_resume();
        let cloud = live.can_revoke_cloud_speech();
        let screen = live.screen_control.automatic();
        let stop = live.answer_controls().stop;
        let asks = live.answers() && !live.broke_off() && (!paused || stop.is_some());
        let state = live.state();
        let glyph = match state.tone {
            Tone::Danger => Some(Icon::Error),
            Tone::Warning => Some(Icon::Warning),
            _ => None,
        };
        let alert = glyph.map_or(0., |_| rem + space::S);
        let words = [state.words, state.short].map(|(en, ru)| style.t(en, ru));
        let presents = live.presentation.status(self.cx);
        let presenting = style.t("Presenting", "Показ идёт");
        let (hint_en, hint_ru) = quick_actions::HINT.short;
        let hint = style.t(hint_en, hint_ru);
        let stop_word = style.t("Stop", "Остановить");
        let mark = page::mark(theme, state.tone);
        let widths = StripWidths {
            rem,
            mark: mark
                .as_ref()
                .map_or(0., |_| page::MARK * rem + space::S + space::XXS),
            state: words.map(|words| alert + words_width(words.into(), text::heading(), window)),
            alert: glyph.map(|_| rem),
            clock: page::clock_width(&live.clock(), window),
            // Stop needs room too, so nothing moves when it comes.
            ask: asks.then(|| {
                self.strip_word(hint, window)
                    .max(self.strip_word(stop_word, window))
            }),
            presenting: presents
                .as_ref()
                .map(|_| self.strip_word(presenting, window)),
            resume: paused.then(|| self.strip_word(style.t("Resume", "Продолжить"), window)),
            icons: 2
                + usize::from(!live.hears_no_more())
                + usize::from(cloud)
                + usize::from(screen),
        };
        let fit = fit_strip(self.strip_width(), &widths);

        let status = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::M))
            .pl(px(space::XS))
            .text_size(text::heading())
            .child(
                div()
                    .id("compact-status")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(space::S))
                    // A screen reader finds the state where nothing is drawn.
                    .when(!fit.word, |row| row.min_w(px(1.)).h(rems(1.)))
                    .whitespace_nowrap()
                    .font_weight(FontWeight::SEMIBOLD)
                    .children(
                        mark.filter(|_| fit.mark)
                            .map(|mark| mark.mr(px(space::XXS))),
                    )
                    .when_some(glyph, |row, glyph| {
                        row.text_color(rgb(p.tone(state.tone)))
                            .child(icon_glyph(glyph, p.tone(state.tone)))
                    })
                    .children(fit.word.then_some(words[usize::from(fit.short)]))
                    .tooltip(kit::tooltip(theme, self.strip_detail()))
                    .relative()
                    .children(self.frame.map(|frame| self.status_marker(frame))),
            )
            .when(fit.clock, |row| {
                row.child(
                    div()
                        .relative()
                        .flex_none()
                        .min_w(px(widths.clock))
                        .text_color(rgb(p.muted))
                        .child(live.clock())
                        .children(self.frame.map(|frame| self.clock_marker(frame))),
                )
            });
        let group = || div().flex().flex_none().items_center().gap(px(TIGHT));
        let sources = group()
            // There is nothing to pause once this meeting hears nothing more.
            .when(!live.hears_no_more(), |row| {
                let worded = paused && fit.resume;
                let transport = self.transport(worded, true);
                row.child(transport.when(worded, |button| button.mr(px(space::XS))))
            })
            .when(fit.sources, |row| {
                row.children(AudioSource::ALL.map(|source| self.source_switch(source, false, true)))
            })
            .when(cloud, |row| {
                row.child(self.cloud_control(CloudWords::Icon, Size::Small))
            })
            .when(screen, |row| row.child(self.screen_badge()));
        let presents = presents.map(|output| self.presenting(presenting, fit, output.ready));
        // End is the one press that cannot be taken back lightly, so it never
        // stands right beside another tool.
        let end = div()
            .flex()
            .flex_none()
            .items_center()
            .child(
                div()
                    .flex_none()
                    .mx(px(space::S))
                    .w(px(1.))
                    .h(rems(1.))
                    .bg(theme.hairline()),
            )
            .child(self.end_button(EndWords::Icon, Size::Small));
        let expand = kit::icon_button("compact-expand", Icon::Expand).size(Size::Small);
        let tools = group()
            .child(style.privacy_switch(self.view.privacy_status(), false, self.frame, self.cx))
            .children(fit.actions.then(|| actions(self.frame, style, self.cx)))
            .child(self.tool(
                expand,
                Target::ExpandMeeting,
                style.t("Expand", "Развернуть"),
            ))
            .child(end);
        div()
            .flex()
            .items_center()
            .h(rems(ROW))
            .gap(px(fit.apart))
            .child(status)
            .child(sources)
            .children(presents)
            .child(div().flex_1().ml(px(-fit.apart)))
            .when(asks, |row| {
                row.child(self.strip_ask(if fit.hint {
                    Some([hint, stop_word])
                } else {
                    None
                }))
            })
            .child(tools)
    }

    /// The state's full sentence and everything behind it, for the tooltip.
    fn strip_detail(self) -> String {
        let live = self.live;
        let style = self.style;
        let state = live.state();
        let mut detail = vec![style.t(state.words.0, state.words.1).to_owned()];
        detail.extend(live.stopped(style).map(|stopped| stopped.line.to_owned()));
        if live.status.system_paused {
            detail.push(
                style
                    .t(
                        "Paused for sleep or screen lock. Resume when you are ready.",
                        "Пауза из-за сна или блокировки экрана. Продолжите, когда будете готовы.",
                    )
                    .to_owned(),
            );
        }
        if live.screen_control.automatic() {
            detail.push(
                style
                    .t("Screen context is on", "Контекст экрана включён")
                    .to_owned(),
            );
        }
        detail.join("\n")
    }

    /// Screen context is a state here, not a control: Expand turns it off.
    fn screen_badge(self) -> Stateful<Div> {
        let theme = self.style.theme;
        let name = self.style.t(
            "Screen context is on. Expand to turn it off.",
            "Контекст экрана включён. Разверните, чтобы выключить.",
        );
        div()
            .id("compact-screen-context")
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(Size::Small.height())
            .child(icon_sized(Icon::Screen, rems(0.875)).text_color(rgb(theme.palette.accent)))
            .tooltip(kit::tooltip(theme, name))
            .children(
                self.frame
                    .map(|frame| frame.choice_marker(name.to_owned(), None)),
            )
    }

    /// Others see something of this PC, so the strip says so for as long as
    /// it is true, whatever else there is to tell.
    fn presenting(self, word: &'static str, fit: StripFit, ready: bool) -> Stateful<Div> {
        let theme = self.style.theme;
        let p = theme.palette;
        let icon = if ready { Icon::Present } else { Icon::Warning };
        let button = if fit.presenting {
            kit::button("compact-presenting", word).icon(icon)
        } else {
            kit::icon_button("compact-presenting", icon)
        };
        let manage = self
            .style
            .t("Manage presentation", "Управлять презентацией");
        let button = button
            .role(Role::Quiet)
            .size(Size::Small)
            .build(theme)
            .when(!theme.system_colors, |button| {
                button.text_color(rgb(if ready { p.success } else { p.warning }))
            })
            .tooltip(kit::tooltip(theme, format!("{word}\n{manage}")));
        self.step(
            button,
            &format!("{word}. {manage}"),
            Step::ManagePresentation,
        )
    }

    /// The one sunrise button. It asks for a hint, and stops the answer that
    /// is being written. `words` are Hint and Stop where they have room.
    fn strip_ask(self, words: Option<[&'static str; 2]>) -> Stateful<Div> {
        let style = self.style;
        let theme = style.theme;
        let build = |id: &'static str, icon: Icon, word: usize| {
            match words {
                Some(words) => kit::button(id, words[word]).icon(icon),
                None => kit::icon_button(id, icon),
            }
            .size(Size::Small)
        };
        if let Some(writing) = self.live.answer_controls().stop {
            let name = style.t(STOP.0, STOP.1);
            let button = build("compact-stop", Icon::Stop, 1).role(Role::Insight);
            let button = self.act_once(button.build(theme), move |view, _, cx| {
                view.stop_answer(writing, cx);
            });
            return self
                .named(button, Target::StopAnswer, name)
                .rounded_full()
                .tooltip(kit::tooltip(theme, name));
        }
        let name = hint_label(self.live, style);
        let button = build("compact-hint", Icon::Hint, 0);
        if let Some(reason) = self.blocker() {
            return self
                .waiting(button.role(Role::Insight), Target::Hint, &name, reason)
                .rounded_full();
        }
        let button = button.role(Role::InsightPrimary).build(theme);
        let button = self.act_once(button, |view, window, cx| {
            view.hint_in_place_of_stop(window, cx);
        });
        self.named(button, Target::Hint, name.clone())
            .rounded_full()
            .tooltip(kit::tooltip(theme, name))
    }

    /// An answer that waits for the person to look at it, or one that was
    /// read and left the line to the conversation, with the width it takes.
    /// Without `room` for words it is the sunrise alone.
    fn answer_mark(self, room: f32, window: &mut Window) -> Option<(Stateful<Div>, f32)> {
        let live = self.live;
        let style = self.style;
        let theme = style.theme;
        let written = live.answers()
            && live.view.strip.owner == LineOwner::Words
            && live.answer.controls.stop.is_none();
        let shown = live
            .answer
            .presentation
            .displayed()
            .filter(|answer| written && !answer.text.trim().is_empty())?;
        let step = Step::PreviewAnswer(shown.id());
        let fresh = live.view.unseen_answer.is_some();
        let word = style.t("New answer", "Новый ответ");
        let wide = self.strip_word(word, window) + space::M;
        if fresh && wide <= room {
            let button = kit::button("compact-new-answer", word)
                .role(Role::Insight)
                .size(Size::Small)
                .icon(Icon::Hint)
                .build(theme);
            return Some((self.step(in_line(button), word, step), wide));
        }
        let name = if fresh {
            word
        } else {
            style.t("Show the answer", "Показать ответ")
        };
        let button = kit::icon_button("compact-answer", Icon::Hint)
            .size(Size::Small)
            .icon_ink(theme.palette.insight)
            .build(theme)
            .tooltip(kit::tooltip(theme, name));
        Some((
            self.step(square(button), name, step),
            ROW * self.rem() + space::M,
        ))
    }

    fn draw_line(self, line: StripLine, window: &mut Window) -> Div {
        let style = self.style;
        let theme = style.theme;
        let p = theme.palette;
        let rem = self.rem();
        let room = self.strip_width();
        let spoken = line.spoken(style.russian());
        let icon = rem + space::M;
        let cross = ROW * rem + space::M;
        let reading = |copy: &str, bold: bool, window: &mut Window| {
            let wide = words_width(copy.to_owned().into(), text::reading(), window);
            // The words are measured semibold.
            if bold {
                wide
            } else {
                wide * 0.97
            }
        };
        let say = |(en, ru): (&'static str, &'static str)| style.t(en, ru);
        // `beside` is the room that the icon and the buttons take.
        let copy = |copy: String, ink: u32, beside: f32, bold: bool, window: &mut Window| {
            let mut measure = |copy: &str| reading(copy, bold, window);
            let shown = if bold {
                first_words(&copy, room - beside, &mut measure)
            } else {
                short_message(&copy, room - beside, &mut measure)
            };
            div()
                .id("compact-line")
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(rgb(ink))
                .when(bold, |line| line.font_weight(FontWeight::SEMIBOLD))
                .child(shown)
                .tooltip(kit::tooltip(theme, copy))
        };
        let small = |button: kit::Button| in_line(button.size(Size::Small).build(theme));
        let quiet = |word: &'static str| {
            div()
                .flex_none()
                .text_size(text::body())
                .text_color(rgb(p.muted))
                .child(word)
        };
        let row = div()
            .flex()
            .items_center()
            .gap(px(space::M))
            .h(rems(LINE))
            .pl(px(space::XS))
            .text_size(text::reading())
            .line_height(rems(LINE));
        // Narrator reads the line on request. Only what the person has to
        // answer is announced, so partial speech never interrupts.
        let content = || {
            div()
                .relative()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(space::M))
        };
        let told = |content: Div| {
            content.children(
                self.frame
                    .map(|frame| frame.choice_marker(spoken.clone(), None)),
            )
        };
        match line {
            StripLine::Speech {
                speaker: who,
                words,
            } => {
                let mark = self.answer_mark(room / 3., window);
                let name = speaker(who, style.russian());
                let (color, side) = match who {
                    AudioSource::LocalUser => (p.accent, Icon::Microphone),
                    AudioSource::SystemAudio => (p.voice, Icon::CallAudio),
                };
                // Where the name would take a large part of the line, the
                // icon of the side says who speaks.
                let spelled = reading(name, true, window);
                let (who, wide) = if spelled > 0.25 * room {
                    (icon_glyph(side, color).into_any_element(), rem)
                } else {
                    let name = div()
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(color))
                        .child(name);
                    (name.into_any_element(), spelled)
                };
                let used = wide
                    + space::M
                    + mark.as_ref().map_or(0., |(_, wide)| *wide)
                    // The caret after words that can still change.
                    + space::S;
                let shown = newest_words(&words, room - used, &mut |copy| {
                    reading(copy, false, window)
                });
                row.child(told(content().child(who).child(self.speech(shown))))
                    .children(mark.map(|(button, _)| button))
            }
            StripLine::Answer {
                id,
                sentence,
                written,
            } => {
                let state = written.label().map(say);
                let stated = state.map_or(0., |state| {
                    words_width(state.into(), text::body(), window) + space::M
                });
                let sunrise = icon_glyph(Icon::Hint, p.insight);
                if written == Written::Now {
                    let words = copy(sentence, p.ink, icon + stated, true, window);
                    return row
                        .child(told(content().child(sunrise).child(words)))
                        .children(state.map(quiet));
                }
                let read = style.t("Read the answer", "Читать ответ");
                let spelled = self.strip_word(read, window) + TIGHT;
                let copies = self.live.answer_action(AnswerAction::Copy).is_some();
                let beside = icon + stated + cross + if copies { ROW * rem + TIGHT } else { 0. };
                // The answer's own words need the line more than the label
                // does. Without its words a chevron opens the panel.
                let worded = reading(&sentence, true, window) + beside + spelled <= room;
                let beside = beside + if worded { spelled } else { ROW * rem + TIGHT };
                let open = if worded {
                    small(
                        kit::button("compact-read-answer", read)
                            .role(Role::Quiet)
                            .trailing(Icon::ChevronRight),
                    )
                } else {
                    small(kit::icon_button("compact-read-answer", Icon::ChevronRight))
                        .w(rems(ROW))
                        .tooltip(kit::tooltip(theme, read))
                };
                let back = style.t("Back to the conversation", "Вернуться к разговору");
                let close = small(kit::icon_button("compact-conversation", Icon::Close))
                    .w(rems(ROW))
                    .tooltip(kit::tooltip(theme, back));
                let words = copy(sentence, p.ink, beside, true, window);
                row.child(told(content().child(sunrise).child(words)))
                    .children(state.map(quiet))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(TIGHT))
                            .when(copies, |tools| {
                                tools.child(square(self.answer_tool(AnswerAction::Copy)))
                            })
                            .child(self.step(open, read, Step::ReadAnswer))
                            .child(self.step(close, back, Step::PutAnswerAway(id))),
                    )
            }
            StripLine::Writing => {
                let words = copy(say(line::WRITING).to_owned(), p.insight, icon, true, window);
                row.child(told(
                    content()
                        .child(kit::spinner(theme, "compact-writing"))
                        .child(words),
                ))
            }
            StripLine::StopCloud => row.child(self.stop_cloud_line(room, window)),
            StripLine::Note(note) => {
                let whole = reading(say(note), false, window);
                // A note that loses its second sentence leaves the mark the
                // room for its words.
                let said = if whole + cross <= room {
                    whole
                } else {
                    first_sentence(say(note)).map_or(whole, |first| reading(&first, false, window))
                };
                let mark = self.answer_mark(room - said, window);
                let used = mark.as_ref().map_or(0., |(_, wide)| *wide);
                let words = copy(say(note).to_owned(), p.muted, used, false, window);
                row.child(told(content().child(words)))
                    .children(mark.map(|(button, _)| button))
            }
            StripLine::Problem {
                text: problem,
                fix,
                marked,
                closes,
            } => {
                // A problem that lasts already marks the state in the row
                // above, so the line only explains it.
                let mark = marked.map(|tone| match tone {
                    Tone::Accent => icon_glyph(Icon::Info, p.muted),
                    _ => icon_glyph(Icon::Warning, p.warning),
                });
                let beside = if mark.is_some() { icon } else { 0. }
                    + if closes.is_some() { cross } else { 0. };
                // What happened matters more than the word on the button.
                let least =
                    first_sentence(&problem).map_or(0., |first| reading(&first, false, window));
                let fix = fix.and_then(|fix| {
                    let words = [fix.label(), fix.short()].into_iter().find_map(|words| {
                        let wide = self.strip_word(say(words), window) + space::M;
                        (least + beside + wide <= room).then_some((say(words), wide))
                    });
                    match words {
                        Some((word, wide)) => Some((fix, Some(word), wide)),
                        // The row above already has the icon of End.
                        None if fix == Fix::End => None,
                        None => Some((fix, None, cross)),
                    }
                });
                let beside = beside + fix.as_ref().map_or(0., |(_, _, wide)| *wide);
                // Refused privacy is announced: others may see Freely.
                let privacy = matches!(fix, Some((Fix::RetryPrivacy(_), ..)));
                let words = copy(problem, p.ink, beside, false, window);
                let content = content().children(mark).child(words);
                let content = match self.frame.filter(|_| privacy) {
                    Some(frame) => {
                        content.child(frame.marker(Target::PrivacyStatus, spoken.clone(), None))
                    }
                    None => told(content),
                };
                row.child(content)
                    .children(fix.map(|(fix, word, _)| self.strip_fix(fix, word)))
                    .children(closes.map(|close| self.strip_close(close)))
            }
        }
    }

    /// The newest words. The ones that can still change are in the accent,
    /// with a caret after them.
    fn speech(self, words: Vec<Words>) -> Div {
        let p = self.style.theme.palette;
        let live = words.last().is_some_and(|run| run.live);
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .gap(rems(0.28))
            .children(words.into_iter().map(|run| {
                div()
                    .flex_none()
                    .text_color(rgb(if run.live { p.accent } else { p.ink }))
                    .child(run.text)
            }))
            .when(live, |words| {
                words.child(
                    div()
                        .flex_none()
                        .w(px(2.))
                        .h(rems(1.125))
                        .rounded_full()
                        .bg(rgb(p.accent)),
                )
            })
    }

    /// The button that fixes what the line says, with a `word` or as an icon.
    fn strip_fix(self, fix: Fix, word: Option<&'static str>) -> Stateful<Div> {
        let theme = self.style.theme;
        let (en, ru) = fix.label();
        let label = self.style.t(en, ru);
        let icon = match fix {
            Fix::ChangeShortcut => Icon::Keyboard,
            Fix::OpenSound => Icon::External,
            Fix::End => Icon::End,
            _ => Icon::Retry,
        };
        let id = "compact-fix";
        let button = match word {
            Some(word) => kit::button(id, word).icon(icon),
            None => kit::icon_button(id, icon),
        }
        .size(Size::Small);
        let built = |button: kit::Button| {
            let button = in_line(button.build(theme));
            match word {
                Some(word) if word == label => button,
                Some(_) => button.tooltip(kit::tooltip(theme, label)),
                None => button.w(rems(ROW)).tooltip(kit::tooltip(theme, label)),
            }
        };
        match fix {
            Fix::RetryStopped(sources, revision) => {
                self.step(built(button), label, Step::RetryAudio(sources, revision))
            }
            Fix::RetryAnswer(retry) => {
                let button = self.act_once(built(button), move |view, window, cx| {
                    view.repeat_answer(retry, window, cx);
                });
                self.named(button, Target::RetryAnswer, label)
            }
            Fix::RetryPrivacy(shown) => {
                self.choice(built(button), label, Choice::RetryPrivacy(shown))
            }
            Fix::ChangeShortcut => {
                let button = self.act(built(button), |view, window, cx| {
                    view.invoke_meeting_panel_button(Target::OpenShortcuts, window, cx);
                });
                self.named(button, Target::OpenShortcuts, label)
            }
            Fix::End => self.step(built(button), label, Step::End),
            Fix::OpenSound => self.step(
                built(button),
                label,
                Step::OpenFix(crate::windows_app::meeting_layout::Fix::Sound),
            ),
        }
    }

    /// Puts a message away. The words of the call have the line again.
    fn strip_close(self, close: Close) -> Stateful<Div> {
        let theme = self.style.theme;
        let name = self.style.t("Dismiss", "Закрыть");
        let button = square(
            kit::icon_button("compact-dismiss", Icon::Close)
                .size(Size::Small)
                .build(theme),
        )
        .tooltip(kit::tooltip(theme, name));
        match close {
            Close::Step(step) => self.step(button, name, step),
            Close::Notice(drawn) => {
                let button = self.act(button, move |view, _, cx| {
                    view.dismiss_meeting_notice(&drawn, cx);
                });
                self.named(button, Target::DismissMeetingNotice, name)
            }
        }
    }

    /// Stopping cloud audio cannot be undone for this meeting, so it asks
    /// first, on the line by itself. UI Automation announces the question and
    /// reads it before Stop and Cancel.
    fn stop_cloud_line(self, room: f32, window: &mut Window) -> Div {
        let style = self.style;
        let theme = style.theme;
        let consequence = style.t(
            "Transcription stops for the rest of this meeting.",
            "Расшифровка остановится до конца встречи.",
        );
        let question = style.t("Stop sending audio?", "Остановить отправку звука?");
        let name = style.t("Stop sending audio", "Остановить отправку звука");
        let short = style.t("Stop", "Остановить");
        let cancel = style.t("Cancel", "Отмена");
        let whole = format!("{question} {consequence}");
        // Without an icon in front of its word.
        let plain = |word: &str, window: &mut Window| {
            self.strip_word(word, window) - 0.875 * self.rem() - space::S + space::M
        };
        let asked = self.rem()
            + space::M
            + words_width(question.into(), text::reading(), window)
            + plain(cancel, window);
        let stop = if asked + plain(name, window) <= room {
            name
        } else {
            short
        };
        let button = |id, word, role, target, name: &str, wait: Reason| {
            let button = kit::button(id, word).role(role).size(Size::Small);
            in_line(self.command(button, target, name, wait))
        };
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(space::M))
            .child(
                div()
                    .id("compact-stop-cloud")
                    .relative()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(space::M))
                    .child(icon_glyph(Icon::Warning, theme.palette.warning))
                    .child(
                        cut(1, move || question)
                            .flex_1()
                            .text_color(rgb(theme.palette.ink)),
                    )
                    .tooltip(kit::tooltip(theme, whole.clone()))
                    .children(
                        self.frame
                            .map(|frame| frame.marker(Target::CloudSpeechStatus, whole, None)),
                    ),
            )
            .child(button(
                "compact-confirm-stop-cloud-audio",
                stop,
                Role::Destructive,
                Target::ConfirmStopCloudAudio,
                name,
                None,
            ))
            .child(button(
                "compact-cancel-stop-cloud-audio",
                cancel,
                Role::Quiet,
                Target::CancelStopCloudAudio,
                cancel,
                None,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::state::State;
    use super::*;

    /// The widths of the words at 100 %, the wider language of each.
    fn strip(rem: f32) -> StripWidths {
        let word = |width: f32| button_width(width * rem / 16., rem);
        StripWidths {
            rem,
            mark: page::MARK * rem + space::S + space::XXS,
            state: [72. * rem / 16., 72. * rem / 16.],
            alert: None,
            clock: 42. * rem / 16.,
            ask: Some(word(80.)),
            presenting: None,
            resume: None,
            icons: 3,
        }
    }

    fn room(rem: f32) -> f32 {
        30. * rem - 2. * EDGE - space::XS
    }

    #[test]
    fn the_usual_strip_says_everything() {
        for rem in [16., 20., 24., 32., 36.] {
            let fit = fit_strip(
                room(rem),
                &StripWidths {
                    ask: Some(button_width(30. * rem / 16., rem)),
                    ..strip(rem)
                },
            );
            assert!(!fit.short && fit.clock && fit.hint, "{rem}: {fit:?}");
        }
    }

    #[test]
    fn a_long_state_says_less_before_hint_loses_its_word_and_the_clock_stays() {
        let long = StripWidths {
            state: [170., 100.],
            ask: Some(button_width(30., 16.)),
            ..strip(16.)
        };
        let fit = fit_strip(room(16.), &long);
        assert!(fit.short && fit.clock && fit.hint, "{fit:?}");
        assert!(!fit.mark);
        let fit = fit_strip(room(16.), &StripWidths { icons: 5, ..long });
        assert!(fit.short && fit.clock && !fit.hint, "{fit:?}");
    }

    #[test]
    fn a_paused_strip_keeps_the_word_on_resume_before_the_clock() {
        let paused = StripWidths {
            state: [106., 106.],
            ask: None,
            resume: Some(button_width(76., 16.)),
            ..strip(16.)
        };
        let fit = fit_strip(room(16.), &paused);
        assert!(fit.resume, "{fit:?}");
        // Nothing helps in a window that is far too small.
        let fit = fit_strip(100., &paused);
        assert!(!fit.resume && !fit.clock && fit.apart == space::S);
    }

    /// Every state of a meeting, as the strip has to show it.
    fn states() -> Vec<State> {
        use crate::windows_app::{surface_fixture::meeting_state, CloudAudio};
        use freely_core::{
            AppError, AppErrorCategory, AppErrorDomain, SessionPhase as Phase, SourceStatus,
        };
        let phases = [
            Phase::Idle,
            Phase::Preparing,
            Phase::Running,
            Phase::Recovering,
            Phase::Paused,
            Phase::Stopping,
        ];
        let sides: [&[AudioSource]; 4] = [
            &[],
            &AudioSource::ALL,
            &[AudioSource::LocalUser],
            &[AudioSource::SystemAudio],
        ];
        let cloud = [
            CloudAudio::Local,
            CloudAudio::Sharing,
            CloudAudio::Revoking,
            CloudAudio::Revoked,
        ];
        let mut states: Vec<State> = Vec::new();
        for (phase, stopped) in phases
            .into_iter()
            .flat_map(|phase| sides.map(|stopped| (phase, stopped)))
        {
            for (cloud, transcribes) in cloud
                .into_iter()
                .flat_map(|cloud| [(cloud, false), (cloud, true)])
            {
                let mut live = meeting_state(false);
                live.status.phase = phase;
                live.cloud_audio = cloud;
                live.transcription_only = transcribes;
                for side in stopped {
                    let failed = SourceStatus::Failed(AppError::new(
                        AppErrorDomain::Audio,
                        AppErrorCategory::Interrupted,
                        "The device is gone.",
                        "test",
                    ));
                    live.status.sources.insert(*side, failed);
                }
                let state = live.state();
                if !states.contains(&state) {
                    states.push(state);
                }
            }
        }
        states
    }

    #[test]
    fn expand_and_end_stay_in_the_window_whatever_the_strip_has_to_say() {
        let states = states();
        assert!(states.len() > 9, "{states:?}");
        for state in &states {
            for word in [state.short.0, state.short.1] {
                for (window, rem) in [(360., 16.), (480., 24.), (480., 32.), (360., 32.)] {
                    let alert = matches!(state.tone, Tone::Warning | Tone::Danger).then_some(rem);
                    // No letter of the row is wider than this on average.
                    let words = alert.map_or(0., |sign| sign + space::S)
                        + word.chars().count() as f32 * 0.6 * rem;
                    let paused = state.short.0 == "Paused" || state.short.0 == "Auto-paused";
                    let widths = StripWidths {
                        state: [2. * words, words],
                        alert,
                        ask: (!paused).then(|| button_width(5. * rem, rem)),
                        resume: paused.then(|| button_width(5. * rem, rem)),
                        ..strip(rem)
                    };
                    let room = window - 2. * EDGE - space::XS;
                    let fit = fit_strip(room, &widths);
                    let needs = widths.needs(&fit);
                    assert!(
                        needs <= room,
                        "{word} at {window} and {rem}: {needs}, {fit:?}"
                    );
                    // A state without a sign is told by its word alone. That
                    // goes only from a strip made narrow at very large text.
                    if rem < 32. {
                        assert!(fit.word || alert.is_some(), "{word}: {fit:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_problem_loses_its_word_before_a_control_leaves() {
        let stopped = StripWidths {
            state: [170., 110.],
            alert: Some(16.),
            ..strip(16.)
        };
        // From a wide strip to one that has no room for its icons.
        let mut steps = Vec::new();
        for room in (160..480).rev() {
            let fit = fit_strip(room as f32, &stopped);
            let step = [fit.word, fit.actions, fit.sources];
            if steps.last() != Some(&step) {
                steps.push(step);
            }
        }
        assert_eq!(
            steps,
            [
                [true, true, true],
                [false, true, true],
                [false, false, true],
                [false, false, false],
            ]
        );
    }

    #[test]
    fn more_room_never_takes_a_word_away() {
        let widths = StripWidths {
            state: [170., 100.],
            presenting: Some(button_width(74., 16.)),
            icons: 5,
            ..strip(16.)
        };
        let said = |fit: StripFit| {
            [
                fit.mark,
                !fit.short,
                fit.word,
                fit.clock,
                fit.hint,
                fit.presenting,
                fit.actions,
                fit.sources,
            ]
            .map(u8::from)
            .iter()
            .sum::<u8>()
        };
        let mut before = 0;
        for room in 200..900 {
            let now = said(fit_strip(room as f32, &widths));
            assert!(now >= before, "{room}");
            before = now;
        }
        assert_eq!(before, 8);
    }
}

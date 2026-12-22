use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::contrast::Palette;
use crate::windows_app::SetupWindow;
use freely_core::AudioSource;
use freely_desktop::kit;
use freely_desktop::theme::Theme;
use freely_storage::InterfaceLanguage;
use gpui::{div, prelude::*, rgb, Context, Div, SharedString, Window, WindowAppearance};

/// How much the kit leaves of a control that cannot be used now, where the
/// whole of it can fade.
const FADED: f32 = 0.55;

/// A control of this app's own that cannot be used now fades as a whole
/// where the theme can do that.
pub(super) fn faded<T: Styled>(control: T, theme: Theme) -> T {
    if theme.fades() {
        control.opacity(FADED)
    } else {
        control
    }
}

/// A colour in such a control. High contrast has GrayText for it.
pub(super) fn unavailable(color: u32, theme: Theme) -> u32 {
    if theme.system_colors {
        theme.palette.disabled
    } else {
        theme.faint(color)
    }
}

/// The Windows view of the shared [`Theme`]. The named slots predate the
/// shared design system and map onto its roles; new code should read
/// `style.theme` and draw with `freely_desktop::kit`.
#[derive(Clone, Copy)]
pub(in crate::windows_app) struct Style {
    pub(super) language: InterfaceLanguage,
    pub(super) contrast: Option<Palette>,
    pub(in crate::windows_app) theme: Theme,
    pub(super) surface: u32,
    pub(super) ink: u32,
    pub(super) muted: u32,
    warning: u32,
    /// A meeting runs, and its voices stand on the waterline of every page.
    /// They need room above it.
    pub(in crate::windows_app) voices: bool,
}

impl Style {
    /// The Actions palette draws with the shared theme, including the
    /// system colours of a high-contrast theme. Its sheet uses the panel's
    /// surface, and End meeting keeps the panel's warning tone.
    pub(in crate::windows_app) fn action_colors(self) -> Theme {
        let mut theme = self.theme;
        theme.palette.card = self.surface;
        theme.palette.danger = self.warning;
        theme
    }

    pub(in crate::windows_app) fn russian(self) -> bool {
        self.language == InterfaceLanguage::Russian
    }

    pub(super) fn new(
        window: &Window,
        language: InterfaceLanguage,
        opacity: f64,
        cx: &Context<SetupWindow>,
    ) -> Self {
        let contrast = Palette::current(cx);
        let reduce_motion = crate::windows_app::contrast::animations_reduced();
        let theme = match contrast {
            Some(colors) => Theme::system_contrast(colors.theme_palette(), reduce_motion),
            None => Theme::new(
                matches!(
                    window.appearance(),
                    WindowAppearance::Dark | WindowAppearance::VibrantDark
                ),
                false,
                opacity,
                false,
                reduce_motion,
            ),
        };
        let palette = theme.palette;
        Self {
            language,
            contrast,
            theme,
            surface: palette.card,
            ink: palette.ink,
            muted: palette.muted,
            warning: palette.danger,
            voices: false,
        }
    }

    /// The default dark style in `language`, for tests of the words a
    /// view chooses.
    #[cfg(test)]
    pub(in crate::windows_app) fn for_tests(language: InterfaceLanguage) -> Self {
        let theme = Theme::new(true, false, 1., false, false);
        let palette = theme.palette;
        Self {
            language,
            contrast: None,
            theme,
            surface: palette.card,
            ink: palette.ink,
            muted: palette.muted,
            warning: palette.danger,
            voices: false,
        }
    }

    pub(in crate::windows_app) fn t(
        self,
        english: &'static str,
        russian: &'static str,
    ) -> &'static str {
        match self.language {
            InterfaceLanguage::English => english,
            InterfaceLanguage::Russian => russian,
        }
    }

    pub(in crate::windows_app) fn muted(self, text: impl Into<SharedString>) -> Div {
        div()
            .text_sm()
            .text_color(rgb(self.muted))
            .child(text.into())
    }

    pub(super) fn window_feedback(
        self,
        text: impl Into<String>,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Div {
        let text = text.into();
        self.muted(text.clone())
            .when_some(accessibility, |status, frame| {
                status.relative().child(frame.marker(
                    AccessibilityTarget::WindowFeedback,
                    text,
                    None,
                ))
            })
    }

    pub(in crate::windows_app) fn card(self) -> Div {
        kit::card(self.theme)
    }

    pub(super) fn source_name(self, source: AudioSource) -> &'static str {
        match source {
            AudioSource::LocalUser => self.t("Microphone", "Микрофон"),
            AudioSource::SystemAudio => self.t("Meeting audio", "Звук встречи"),
        }
    }

    pub(super) fn alternate_language(self) -> &'static str {
        self.t("Русский", "English")
    }
}

pub(super) fn transcription_status(
    status: &'static str,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
) -> Div {
    style.muted(status).when_some(accessibility, |row, frame| {
        row.relative().child(frame.marker(
            AccessibilityTarget::AnswerModeStatus,
            status.into(),
            None,
        ))
    })
}

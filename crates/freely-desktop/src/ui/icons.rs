//! Freely's line icons. Every glyph is drawn on the same 24-point grid with
//! a 1.8-point round stroke, so icons sit on the text baseline at any size.
//!
//! GPUI draws an SVG as a mask tinted with the element's own text colour, so
//! the stroke colour inside these files does not matter. GPUI's SVG element
//! does not inherit that colour, so [`IconSvg`] takes the surrounding text
//! colour at paint time unless the caller sets one. Register [`Assets`] with
//! `Application::with_assets` before drawing [`icon`].
use anyhow::Result;
use gpui::{
    prelude::*, rems, svg, App, AssetSource, Bounds, ElementId, GlobalElementId, Hitbox,
    InspectorElementId, LayoutId, Pixels, Rems, SharedString, StyleRefinement, Svg, Transformation,
    Window,
};
use std::borrow::Cow;

const PREFIX: &str = "icons/";
const SUFFIX: &str = ".svg";

macro_rules! icons {
    ($($name:ident => $file:literal : $body:literal,)*) => {
        /// The icon vocabulary. Each name describes the meaning, not the shape.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon { $($name,)* }

        impl Icon {
            pub const ALL: &'static [Icon] = &[$(Icon::$name,)*];

            /// The asset path GPUI loads through [`Assets`].
            pub const fn path(self) -> &'static str {
                match self { $(Icon::$name => concat!("icons/", $file, ".svg"),)* }
            }

            const fn body(self) -> &'static str {
                match self { $(Icon::$name => $body,)* }
            }

            fn named(file: &str) -> Option<Self> {
                match file { $($file => Some(Icon::$name),)* _ => None }
            }
        }
    };
}

icons! {
    Microphone => "microphone": r#"<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5.5 11a6.5 6.5 0 0 0 13 0M12 17.5V21M8.5 21h7"/>"#,
    MicrophoneOff => "microphone-off": r#"<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5.5 11a6.5 6.5 0 0 0 13 0M12 17.5V21M8.5 21h7M3.5 3.5l17 17"/>"#,
    CallAudio => "call-audio": r#"<path d="M4 9.5h3.5L12 5.5v13l-4.5-4H4z"/><path d="M15.5 9a4 4 0 0 1 0 6M18 6.5a7.5 7.5 0 0 1 0 11"/>"#,
    CallAudioOff => "call-audio-off": r#"<path d="M4 9.5h3.5L12 5.5v13l-4.5-4H4z"/><path d="M15.5 9.5l5 5M20.5 9.5l-5 5"/>"#,
    Play => "play": r#"<path d="M8 5.5v13l10.5-6.5z"/>"#,
    Pause => "pause": r#"<rect x="7" y="5.5" width="3.5" height="13" rx="1"/><rect x="13.5" y="5.5" width="3.5" height="13" rx="1"/>"#,
    Stop => "stop": r#"<rect x="6.5" y="6.5" width="11" height="11" rx="2"/>"#,
    Hint => "hint": r#"<path d="M3 17.5h18M7 17.5a5 5 0 0 1 10 0M12 5v3.2M4.9 9.2l2 1.7M19.1 9.2l-2 1.7"/>"#,
    Say => "say": r#"<path d="M7 4h10a2.5 2.5 0 0 1 2.5 2.5v7A2.5 2.5 0 0 1 17 16h-6l-4.5 3.5V16H7a2.5 2.5 0 0 1-2.5-2.5v-7A2.5 2.5 0 0 1 7 4zM8.5 8.5h7M8.5 11.5h4.5"/>"#,
    Clarify => "clarify": r#"<circle cx="12" cy="12" r="8.5"/><path d="M9.6 9.6a2.5 2.5 0 1 1 3.4 2.3c-.6.3-1 .8-1 1.5v.4M12 16.8v.1"/>"#,
    Summary => "summary": r#"<path d="M9 7h10M9 12h10M9 17h6M5 7h.01M5 12h.01M5 17h.01"/>"#,
    Screen => "screen": r#"<rect x="3.5" y="4.5" width="17" height="11.5" rx="2"/><path d="M9 20h6M12 16v4"/>"#,
    Present => "present": r#"<rect x="3.5" y="4.5" width="17" height="11.5" rx="2"/><path d="M10.5 7.8v5.4l4.3-2.7zM9 20h6"/>"#,
    Shield => "shield": r#"<path d="M12 3.5l7 2.6v5.4c0 4.3-2.9 7.6-7 9-4.1-1.4-7-4.7-7-9V6.1zM9 12l2.2 2.2L15.5 10"/>"#,
    ShieldOff => "shield-off": r#"<path d="M12 3.5l7 2.6v5.4c0 4.3-2.9 7.6-7 9-4.1-1.4-7-4.7-7-9V6.1zM3.5 3.5l17 17"/>"#,
    Lock => "lock": r#"<rect x="5.5" y="10.5" width="13" height="9.5" rx="2"/><path d="M8.5 10.5V8a3.5 3.5 0 0 1 7 0v2.5"/>"#,
    Unlock => "unlock": r#"<rect x="5.5" y="10.5" width="13" height="9.5" rx="2"/><path d="M8.5 10.5V8a3.5 3.5 0 0 1 6.8-1.2"/>"#,
    ChevronDown => "chevron-down": r#"<path d="M6.5 9.5l5.5 5.5 5.5-5.5"/>"#,
    ChevronUp => "chevron-up": r#"<path d="M6.5 14.5L12 9l5.5 5.5"/>"#,
    ChevronLeft => "chevron-left": r#"<path d="M14.5 6.5L9 12l5.5 5.5"/>"#,
    ChevronRight => "chevron-right": r#"<path d="M9.5 6.5L15 12l-5.5 5.5"/>"#,
    Check => "check": r#"<path d="M5.5 12.5l4.2 4.2 8.8-9.2"/>"#,
    Close => "close": r#"<path d="M6.5 6.5l11 11M17.5 6.5l-11 11"/>"#,
    More => "more": r#"<path stroke-width="2.6" d="M6 12h.01M12 12h.01M18 12h.01"/>"#,
    Settings => "settings": r#"<path d="M4 7h9M17 7h3M4 17h3M11 17h9"/><circle cx="15" cy="7" r="2"/><circle cx="9" cy="17" r="2"/>"#,
    Copy => "copy": r#"<rect x="8.5" y="8.5" width="11" height="11" rx="2"/><path d="M15.5 8.5v-2a2 2 0 0 0-2-2h-7a2 2 0 0 0-2 2v7a2 2 0 0 0 2 2h2"/>"#,
    Pin => "pin": r#"<path d="M9 4h6l-1 5 3.5 3.5h-11L10 9zM12 12.5V20"/>"#,
    Retry => "retry": r#"<path d="M19 12a7 7 0 1 1-2.05-4.95M19 4.2V8h-3.8"/>"#,
    Search => "search": r#"<circle cx="11" cy="11" r="6.5"/><path d="M16 16l4 4"/>"#,
    Info => "info": r#"<circle cx="12" cy="12" r="8.5"/><path d="M12 11v5.5M12 7.8v.1"/>"#,
    Warning => "warning": r#"<path d="M12 4.5l8.5 15h-17zM12 10v4.5M12 17.3v.1"/>"#,
    Error => "error": r#"<circle cx="12" cy="12" r="8.5"/><path d="M9.2 9.2l5.6 5.6M14.8 9.2l-5.6 5.6"/>"#,
    Success => "success": r#"<circle cx="12" cy="12" r="8.5"/><path d="M8.3 12.3l2.6 2.6 4.9-5.2"/>"#,
    Download => "download": r#"<path d="M12 4.5v10M7.5 10.5l4.5 4.5 4.5-4.5M5 19.5h14"/>"#,
    Export => "export": r#"<path d="M14 3.5H7.5a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2h9a2 2 0 0 0 2-2V8zM14 3.5V8h4.5M12 11v6M9.5 14.5L12 17l2.5-2.5"/>"#,
    End => "end": r#"<path d="M14 4.5H7a2 2 0 0 0-2 2v11a2 2 0 0 0 2 2h7M11 12h9M17 8.5l3.5 3.5-3.5 3.5"/>"#,
    Expand => "expand": r#"<path d="M14.5 4.5h5v5M9.5 19.5h-5v-5M19.5 4.5L14 10M4.5 19.5L10 14"/>"#,
    Collapse => "collapse": r#"<path d="M10 4.5V10H4.5M14 19.5V14h5.5M10 10L4.5 4.5M14 14l5.5 5.5"/>"#,
    Language => "language": r#"<circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17M12 3.5c2.4 2.4 3.5 5.2 3.5 8.5s-1.1 6.1-3.5 8.5c-2.4-2.4-3.5-5.2-3.5-8.5s1.1-6.1 3.5-8.5z"/>"#,
    Keyboard => "keyboard": r#"<rect x="3" y="6.5" width="18" height="11" rx="2"/><path d="M7 10h.01M10.3 10h.01M13.6 10h.01M17 10h.01M8 14h8"/>"#,
    External => "external": r#"<path d="M13.5 4.5h6v6M19.5 4.5L11 13M17.5 14v3.5a2 2 0 0 1-2 2h-9a2 2 0 0 1-2-2v-9a2 2 0 0 1 2-2H10"/>"#,
    Hide => "hide": r#"<path d="M3.5 12s3-6 8.5-6c1.6 0 3 .5 4.2 1.2M20.5 12s-3 6-8.5 6c-1.6 0-3-.5-4.2-1.2M4.5 4.5l15 15"/>"#,
    Plus => "plus": r#"<path d="M12 5.5v13M5.5 12h13"/>"#,
    Minus => "minus": r#"<path d="M5.5 12h13"/>"#,
    Refresh => "refresh": r#"<path d="M19.5 9A7.5 7.5 0 0 0 5.6 7.6M4.5 15a7.5 7.5 0 0 0 13.9 1.4M5 4v4h4M19 20v-4h-4"/>"#,
    TextSize => "text-size": r#"<path d="M3.5 18L8 6l4.5 12M5.2 14h5.6M14.5 18l3-8 3 8M15.6 15.3h3.8"/>"#,
    Opacity => "opacity": r##"<circle cx="12" cy="12" r="8.5"/><path fill="#000" d="M12 3.5a8.5 8.5 0 0 1 0 17z"/>"##,
    Transcript => "transcript": r#"<path d="M5 6.5h14M5 10.5h14M5 14.5h9M5 18.5h6"/>"#,
    You => "you": r#"<circle cx="12" cy="8.5" r="3.5"/><path d="M5 19.5a7 7 0 0 1 14 0"/>"#,
    Others => "others": r#"<circle cx="9" cy="9" r="3"/><path d="M3.5 19a5.5 5.5 0 0 1 11 0M15.5 6.3a3 3 0 0 1 0 5.4M17 14a5.5 5.5 0 0 1 3.5 5"/>"#,
    Command => "command": r#"<path d="M9 9V6.5A2.5 2.5 0 1 0 6.5 9H9zM15 9V6.5A2.5 2.5 0 1 1 17.5 9H15zM9 15v2.5A2.5 2.5 0 1 1 6.5 15H9zM15 15v2.5a2.5 2.5 0 1 0 2.5-2.5H15zM9 9h6v6H9z"/>"#,
    Clock => "clock": r#"<circle cx="12" cy="12" r="8.5"/><path d="M12 7.5V12l3 2"/>"#,
    Folder => "folder": r#"<path d="M3.5 7a2 2 0 0 1 2-2h4l2 2.5h7a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2z"/>"#,
    Cloud => "cloud": r#"<path d="M7.5 18.5a4 4 0 0 1-.6-7.96A5.5 5.5 0 0 1 17.6 9.6 4.5 4.5 0 0 1 17 18.5z"/>"#,
    Waveform => "waveform": r#"<path d="M4 10.5v3M8 7v10M12 4.5v15M16 8v8M20 10.5v3"/>"#,
    Key => "key": r#"<circle cx="8" cy="15" r="4"/><path d="M11 12l8-8M16 7l2.5 2.5M14 9l2 2"/>"#,
    Server => "server": r#"<rect x="4" y="4.5" width="16" height="6.5" rx="1.5"/><rect x="4" y="13" width="16" height="6.5" rx="1.5"/><path d="M7.5 7.75h.01M7.5 16.25h.01"/>"#,
    Document => "document": r#"<path d="M8 4.5h8a2 2 0 0 1 2 2v11a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2v-11a2 2 0 0 1 2-2zM9 9h6M9 12.5h6M9 16h3.5"/>"#,
    ArrowRight => "arrow-right": r#"<path d="M5 12h14M13.5 6.5L19 12l-5.5 5.5"/>"#,
    ArrowDown => "arrow-down": r#"<path d="M12 5v14M6.5 13.5L12 19l5.5-5.5"/>"#,
    Trash => "trash": r#"<path d="M5 7h14M10 4.5h4M7 7l.8 11.2a2 2 0 0 0 2 1.8h4.4a2 2 0 0 0 2-1.8L17 7"/>"#,
    Region => "region": r#"<path d="M7 3.5V17h13.5M3.5 7H17v13.5"/>"#,
    Pulse => "pulse": r#"<path d="M3.5 12h4l2-5 4 10 2-5h5"/>"#,
    MoreDetail => "more-detail": r#"<path d="M4.5 6.5h15M4.5 10.5h15M4.5 14.5h6.5M4.5 18.5h5M17 13v7M13.5 16.5h7"/>"#,
    Spinner => "spinner": r#"<path d="M12 3.5a8.5 8.5 0 1 1-8.5 8.5"/>"#,
}

impl Icon {
    /// The complete SVG document for this icon.
    pub fn svg(self) -> String {
        format!(
            concat!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24" "#,
                r##"fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">"##,
                "{}</svg>"
            ),
            self.body()
        )
    }
}

/// An icon sized to the surrounding text, in the surrounding text colour.
/// `text_color` gives it a colour of its own.
pub fn icon(icon: Icon) -> IconSvg {
    icon_sized(icon, rems(1.))
}

/// An icon at an explicit size in rems, so it scales with the text size.
pub fn icon_sized(icon: Icon, size: Rems) -> IconSvg {
    IconSvg {
        svg: svg().path(icon.path()).flex_none().size(size),
        inherit: None,
    }
}

/// An SVG icon that follows the text colour of its parent, including the
/// parent's hover and pressed colours, unless it has a colour of its own.
pub struct IconSvg {
    svg: Svg,
    /// Whether the caller left the colour unset, decided at layout time once
    /// every builder call has been applied.
    inherit: Option<bool>,
}

impl IconSvg {
    /// Rotates or scales the drawing without changing its layout.
    pub fn with_transformation(mut self, transformation: Transformation) -> Self {
        self.svg = self.svg.with_transformation(transformation);
        self
    }
}

impl IntoElement for IconSvg {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Styled for IconSvg {
    fn style(&mut self) -> &mut StyleRefinement {
        self.svg.style()
    }
}

impl Element for IconSvg {
    type RequestLayoutState = ();
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        Element::id(&self.svg)
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        Element::source_location(&self.svg)
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        if self.inherit.is_none() {
            let own = self.svg.style().text.as_ref().and_then(|text| text.color);
            self.inherit = Some(own.is_none());
        }
        self.svg.request_layout(global_id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.svg
            .prepaint(global_id, inspector_id, bounds, request_layout, window, cx)
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.inherit == Some(true) {
            // The parent pushed its text style, hover and pressed colours
            // included, before painting its children.
            let color = window.text_style().color;
            self.svg
                .style()
                .text
                .get_or_insert_with(Default::default)
                .color = Some(color);
        }
        self.svg.paint(
            global_id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        )
    }
}

/// Serves the icon set to GPUI. Other paths resolve to nothing, which GPUI
/// treats as a missing asset rather than an error.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(path
            .strip_prefix(PREFIX)
            .and_then(|file| file.strip_suffix(SUFFIX))
            .and_then(Icon::named)
            .map(|icon| Cow::Owned(icon.svg().into_bytes())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(if PREFIX.starts_with(path) || path.is_empty() {
            Icon::ALL.iter().map(|icon| icon.path().into()).collect()
        } else {
            Vec::new()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_icon_resolves_through_the_asset_source() {
        let mut paths = HashSet::new();
        for &icon in Icon::ALL {
            assert!(paths.insert(icon.path()), "duplicate path {}", icon.path());
            let bytes = Assets
                .load(icon.path())
                .unwrap()
                .unwrap_or_else(|| panic!("missing {}", icon.path()));
            let document = std::str::from_utf8(&bytes).unwrap();
            assert!(document.starts_with("<svg ") && document.ends_with("</svg>"));
            assert_eq!(
                document.matches('<').count(),
                document.matches('>').count(),
                "{} is not well formed",
                icon.path()
            );
            // Every element in a body is self-closing.
            let body = icon.body();
            assert_eq!(
                body.matches('<').count(),
                body.matches("/>").count(),
                "{} has an unclosed element",
                icon.path()
            );
        }
        assert_eq!(Assets.list("icons/").unwrap().len(), Icon::ALL.len());
    }

    #[test]
    fn unknown_assets_are_missing_rather_than_errors() {
        assert!(Assets.load("icons/unknown.svg").unwrap().is_none());
        assert!(Assets.load("fonts/any.ttf").unwrap().is_none());
    }
}

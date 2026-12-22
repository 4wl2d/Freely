//! The pages that take the place of the meeting's views: Ask about screen
//! and what Freely Presentation shows. The question stays over them, and so
//! does what went wrong with the meeting meanwhile.
use super::fill::{late, Parts};
use super::{message_column, Page};
use crate::windows_app::view::page::{stack, Screen};
use crate::windows_app::view::sheet::Paint;
use crate::windows_app::{presentation, screen_context};
use freely_desktop::theme::space;
use gpui::{div, prelude::*, px, Window};

impl Page<'_> {
    /// The open page with the `composer` over it. Without one the composer
    /// goes back to the meeting.
    pub(super) fn sheet<E: IntoElement>(
        self,
        composer: Option<E>,
        parts: &Parts,
        window: &mut Window,
    ) -> (Option<Screen>, Option<E>) {
        let live = self.live;
        let style = self.style;
        let private = self.view.privacy_status().enabled;
        let Some(sheet) = screen_context::sheet(live, style, self.frame, self.cx)
            .or_else(|| presentation::sheet(live, private, style, self.frame, self.cx))
        else {
            return (None, composer);
        };
        let messages = late(parts.clone(), |page, window| {
            let told = message_column(page.messages(window), page.gap());
            div().children(told.map(|told| div().pt(px(space::S)).child(told)))
        });
        let above = stack().children(composer).child(messages);
        let paint = Paint {
            style,
            frame: self.frame,
            cx: self.cx,
        };
        let screen = sheet.screen(
            self.header(self.tells_of_a_stopped_side(window)),
            [above.into_any_element()],
            paint,
        );
        (Some(screen), None)
    }
}

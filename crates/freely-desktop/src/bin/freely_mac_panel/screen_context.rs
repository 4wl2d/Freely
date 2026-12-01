use super::PanelView;
use crate::preparation::{option, text};
use crate::Message;
use freely_mac_host::protocol::{
    MeetingLanguage, ScreenContextAction, ScreenContextData, ScreenContextFailure,
    ScreenContextPreview, ScreenContextReply, ScreenContextRequest, ScreenContextRoute,
    ScreenContextSource, MAX_SCREEN_PREVIEW_PNG_BYTES,
};
use gpui::{
    div, img, point, prelude::*, px, rgb, App, Context, Div, ElementId, Image, ImageFormat,
    KeyDownEvent, RenderImage, ScrollHandle, SharedString, Stateful, Window,
};
use objc2::AnyThread;
use objc2_foundation::{NSData, NSDataBase64DecodingOptions, NSString};
use std::sync::Arc;

#[derive(Clone)]
pub enum Action {
    Open,
    Refresh,
    RequestPermission,
    Preview(String),
    SendOnce(String),
    Close,
}

#[derive(Default)]
pub(crate) struct ScreenPicker {
    next_request: u64,
    picker: Option<Picker>,
    pub(super) scroll: ScrollHandle,
}

struct Picker {
    route: ScreenContextRoute,
    sources: Vec<ScreenContextSource>,
    pending: Option<Pending>,
    preview: Option<Preview>,
    error: Option<ScreenContextFailure>,
}

struct Pending {
    request_id: u64,
    expected: Expected,
}

enum Expected {
    Sources,
    Permission,
    Preview(String),
    Sent,
}

struct Preview {
    id: String,
    source: String,
    image: Arc<RenderImage>,
}

impl Picker {
    fn take_expected(&mut self, reply: &ScreenContextReply) -> Option<Expected> {
        if self.route != reply.route || self.pending.as_ref()?.request_id != reply.request_id {
            return None;
        }
        self.pending.take().map(|pending| pending.expected)
    }

    fn clear_preview(&mut self, window: &mut Window) {
        if let Some(preview) = self.preview.take() {
            let _ = window.drop_image(preview.image);
        }
    }
}

impl ScreenPicker {
    pub(crate) fn is_open(&self) -> bool {
        self.picker.is_some()
    }

    pub(crate) fn update_route(
        &mut self,
        route: Option<&ScreenContextRoute>,
        window: &mut Window,
    ) -> Option<ScreenContextRequest> {
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| Some(&picker.route) != route)
        {
            return self.close(window);
        }
        None
    }

    fn increment_request(&mut self) -> u64 {
        self.next_request = self.next_request.wrapping_add(1).max(1);
        self.next_request
    }

    pub(crate) fn close(&mut self, window: &mut Window) -> Option<ScreenContextRequest> {
        let mut picker = self.picker.take()?;
        picker.clear_preview(window);
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        Some(ScreenContextRequest {
            request_id: self.increment_request(),
            route: picker.route,
            action: ScreenContextAction::Revoke,
        })
    }

    fn request(
        &mut self,
        action: ScreenContextAction,
        expected: Expected,
    ) -> Option<ScreenContextRequest> {
        let request_id = self.increment_request();
        let picker = self.picker.as_mut()?;
        picker.pending = Some(Pending {
            request_id,
            expected,
        });
        picker.error = None;
        Some(ScreenContextRequest {
            request_id,
            route: picker.route.clone(),
            action,
        })
    }

    pub(crate) fn action(
        &mut self,
        action: Action,
        route: Option<&ScreenContextRoute>,
        question: Option<String>,
        window: &mut Window,
    ) -> Option<ScreenContextRequest> {
        if matches!(action, Action::Close) {
            return self.close(window);
        }
        let route = route?;
        if matches!(action, Action::Open) && self.picker.is_none() {
            self.picker = Some(Picker {
                route: route.clone(),
                sources: Vec::new(),
                pending: None,
                preview: None,
                error: None,
            });
            return self.request(ScreenContextAction::List, Expected::Sources);
        }

        let picker = self
            .picker
            .as_mut()
            .filter(|picker| &picker.route == route)?;
        match action {
            Action::Refresh if picker.pending.is_none() && picker.preview.is_none() => {
                picker.sources.clear();
                self.request(ScreenContextAction::List, Expected::Sources)
            }
            Action::RequestPermission
                if picker.pending.is_none()
                    && picker.error == Some(ScreenContextFailure::PermissionRequired) =>
            {
                self.request(ScreenContextAction::RequestPermission, Expected::Permission)
            }
            Action::Preview(source_id)
                if picker.sources.iter().any(|source| source.id == source_id)
                    && !matches!(
                        picker.pending.as_ref().map(|pending| &pending.expected),
                        Some(Expected::Sources | Expected::Permission | Expected::Sent)
                    ) =>
            {
                picker.clear_preview(window);
                self.scroll.set_offset(point(px(0.0), px(0.0)));
                self.request(
                    ScreenContextAction::Preview {
                        source_id: source_id.clone(),
                        display_crop: None,
                    },
                    Expected::Preview(source_id),
                )
            }
            Action::SendOnce(preview_id)
                if picker
                    .preview
                    .as_ref()
                    .is_some_and(|preview| preview.id == preview_id) =>
            {
                let Some(question) = question.filter(|question| !question.trim().is_empty()) else {
                    picker.error = Some(ScreenContextFailure::EmptyQuestion);
                    return None;
                };
                picker.clear_preview(window);
                self.request(
                    ScreenContextAction::SendOnce {
                        preview_id,
                        question,
                    },
                    Expected::Sent,
                )
            }
            _ => None,
        }
    }

    pub(crate) fn received(
        &mut self,
        reply: ScreenContextReply,
        route: Option<&ScreenContextRoute>,
        window: &mut Window,
        cx: &App,
    ) -> Option<ScreenContextRequest> {
        if Some(&reply.route) != route {
            return None;
        }
        let picker = self.picker.as_mut()?;
        if reply.request_id == 0 && picker.route == reply.route {
            let error = match reply.result {
                Err(error) => error,
                Ok(ScreenContextData::Revoked) => ScreenContextFailure::Stale,
                _ => return None,
            };
            picker.clear_preview(window);
            if picker.pending.is_none() {
                picker.sources.clear();
                picker.error = Some(error);
            }
            return None;
        }
        let expected = picker.take_expected(&reply)?;
        picker.error = None;
        match (expected, reply.result) {
            (_, Err(error)) => picker.error = Some(error),
            (Expected::Sources, Ok(ScreenContextData::Sources(sources))) => {
                picker.sources = sources;
            }
            (Expected::Permission, Ok(ScreenContextData::PermissionGranted)) => {
                picker.sources.clear();
                return self.request(ScreenContextAction::List, Expected::Sources);
            }
            (Expected::Preview(source), Ok(ScreenContextData::Preview(preview))) => {
                let decoded = if preview.source_id == source {
                    decode_preview(preview, cx)
                } else {
                    Err(ScreenContextFailure::Stale)
                };
                match decoded {
                    Ok(preview) => picker.preview = Some(preview),
                    Err(error) => {
                        picker.error = Some(error);
                        let route = picker.route.clone();
                        return Some(ScreenContextRequest {
                            request_id: self.increment_request(),
                            route,
                            action: ScreenContextAction::Revoke,
                        });
                    }
                }
            }
            (Expected::Sent, Ok(ScreenContextData::Sent)) => {
                self.picker = None;
                self.scroll.set_offset(point(px(0.0), px(0.0)));
            }
            _ => picker.error = Some(ScreenContextFailure::Stale),
        }
        None
    }
}

fn decode_preview(
    preview: ScreenContextPreview,
    cx: &App,
) -> Result<Preview, ScreenContextFailure> {
    if preview.png_base64.len() > MAX_SCREEN_PREVIEW_PNG_BYTES.div_ceil(3) * 4 {
        return Err(ScreenContextFailure::PreviewTooLarge);
    }
    let data = NSData::initWithBase64EncodedString_options(
        NSData::alloc(),
        &NSString::from_str(&preview.png_base64),
        NSDataBase64DecodingOptions::empty(),
    )
    .ok_or(ScreenContextFailure::Unavailable)?;
    if data.len() > MAX_SCREEN_PREVIEW_PNG_BYTES {
        return Err(ScreenContextFailure::PreviewTooLarge);
    }
    let png = data.to_vec();
    check_png_header(&png, preview.width, preview.height)?;
    let image = Image::from_bytes(ImageFormat::Png, png)
        .to_image_data(cx.svg_renderer())
        .map_err(|_| ScreenContextFailure::Unavailable)?;
    Ok(Preview {
        id: preview.preview_id,
        source: preview.source_id,
        image,
    })
}

fn check_png_header(png: &[u8], width: u32, height: u32) -> Result<(), ScreenContextFailure> {
    const PNG_IHDR: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";
    const MAX_PREVIEW_EDGE: u32 = 2048;
    let header = png.get(..25).ok_or(ScreenContextFailure::Unavailable)?;
    if !header.starts_with(PNG_IHDR)
        || header[16..20] != width.to_be_bytes()
        || header[20..24] != height.to_be_bytes()
        || width == 0
        || height == 0
    {
        return Err(ScreenContextFailure::Unavailable);
    }
    if width > MAX_PREVIEW_EDGE || height > MAX_PREVIEW_EDGE || header[24] > 8 {
        return Err(ScreenContextFailure::PreviewTooLarge);
    }
    Ok(())
}

pub(super) fn control(
    cx: &Context<PanelView>,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    action: Action,
) -> Stateful<Div> {
    let key_action = action.clone();
    option(id, label, selected)
        .on_click(cx.listener(move |view, _, _, _| {
            let _ = view.send.send(Message::ScreenContext(action.clone()));
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
            let modifiers = event.keystroke.modifiers;
            if !modifiers.control
                && !modifiers.alt
                && !modifiers.platform
                && !modifiers.shift
                && matches!(event.keystroke.key.as_str(), "enter" | "space")
            {
                cx.stop_propagation();
                let _ = view.send.send(Message::ScreenContext(key_action.clone()));
            }
        }))
}

pub(super) fn render(
    state: &ScreenPicker,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
    let content = div().flex().flex_col().gap_2();
    let Some(picker) = &state.picker else {
        return content;
    };
    let tr = |english, russian| text(language, english, russian);
    let pending = picker.pending.as_ref().map(|pending| &pending.expected);
    let source_actions = !matches!(
        pending,
        Some(Expected::Sources | Expected::Permission | Expected::Sent)
    );
    content
        .child(
            div()
                .text_sm()
                .text_color(rgb(0xb9c5dc))
                .child(tr("Recipient of the image", "Получатель кадра")),
        )
        .child(format!(
            "{} · {}",
            picker.route.provider, picker.route.model
        ))
        .child(tr(
            "Review the frame, write your question, then choose Send once.",
            "Проверьте кадр, введите вопрос и нажмите «Отправить один кадр».",
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when(pending.is_none() && picker.preview.is_none(), |actions| {
                    actions.child(control(
                        cx,
                        "screen-refresh",
                        tr("Refresh sources", "Обновить источники"),
                        false,
                        Action::Refresh,
                    ))
                })
                .when(
                    picker.error == Some(ScreenContextFailure::PermissionRequired)
                        && pending.is_none(),
                    |actions| {
                        actions.child(control(
                            cx,
                            "screen-permission",
                            tr("Request screen access", "Запросить доступ к экрану"),
                            false,
                            Action::RequestPermission,
                        ))
                    },
                )
                .child(control(
                    cx,
                    "screen-close",
                    tr("Close and revoke", "Закрыть и отозвать"),
                    false,
                    Action::Close,
                )),
        )
        .when_some(pending, |content, pending| {
            content.child(match pending {
                Expected::Sources => tr("Looking for sources…", "Ищем источники…"),
                Expected::Permission => tr("Waiting for screen access…", "Ожидаем разрешение…"),
                Expected::Preview(_) => tr("Preparing preview…", "Готовим предпросмотр…"),
                Expected::Sent => tr("Sending one frame…", "Отправляем один кадр…"),
            })
        })
        .when_some(picker.error, |content, error| {
            content.child(
                div()
                    .text_color(rgb(0xffbead))
                    .child(error_label(error, language)),
            )
        })
        .when_some(picker.preview.as_ref(), |content, preview| {
            content
                .when_some(
                    picker
                        .sources
                        .iter()
                        .find(|source| source.id == preview.source),
                    |content, source| {
                        content.child(format!(
                            "{} · {}",
                            tr("Selected source", "Выбранный источник"),
                            source.label
                        ))
                    },
                )
                .child(
                    img(Arc::clone(&preview.image))
                        .flex_none()
                        .w_full()
                        .h(px(192.0)),
                )
                .child(control(
                    cx,
                    "screen-send-once",
                    tr("Send once with question", "Отправить один кадр с вопросом"),
                    true,
                    Action::SendOnce(preview.id.clone()),
                ))
        })
        .when(source_actions, |content| {
            content
                .child(tr(
                    "Choose a window or display",
                    "Выберите окно или дисплей",
                ))
                .when(
                    picker.sources.is_empty() && picker.error.is_none(),
                    |content| {
                        content.child(tr("No sources available.", "Нет доступных источников."))
                    },
                )
                .children(picker.sources.iter().enumerate().map(|(index, source)| {
                    let kind = if source.is_display {
                        tr("Display", "Дисплей")
                    } else {
                        tr("Window", "Окно")
                    };
                    let selected = picker
                        .preview
                        .as_ref()
                        .is_some_and(|p| p.source == source.id)
                        || matches!(pending, Some(Expected::Preview(id)) if id == &source.id);
                    control(
                        cx,
                        ("screen-source", index),
                        format!("{kind} · {}", source.label),
                        selected,
                        Action::Preview(source.id.clone()),
                    )
                }))
        })
}

fn error_label(error: ScreenContextFailure, language: MeetingLanguage) -> &'static str {
    let tr = |english, russian| text(language, english, russian);
    match error {
        ScreenContextFailure::Unavailable => tr(
            "Screen context is unavailable.",
            "Контекст экрана недоступен.",
        ),
        ScreenContextFailure::PermissionRequired => tr(
            "Screen recording permission is required.",
            "Требуется разрешение на запись экрана.",
        ),
        ScreenContextFailure::SourceUnavailable => tr(
            "The source is unavailable. Refresh and choose again.",
            "Источник недоступен. Обновите список и выберите источник снова.",
        ),
        ScreenContextFailure::PreviewTooLarge => tr(
            "The frame is too large. Choose a different source.",
            "Кадр слишком большой. Выберите другой источник.",
        ),
        ScreenContextFailure::Stale => tr(
            "The frame expired. Refresh the list or choose a source again.",
            "Кадр устарел. Обновите список или выберите источник снова.",
        ),
        ScreenContextFailure::EmptyQuestion => tr(
            "Enter or finish composing a question first.",
            "Введите вопрос или завершите ввод текста.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_id_or_route_cannot_consume_the_pending_reply() {
        let route = ScreenContextRoute {
            session_id: "current".into(),
            provider: "local".into(),
            model: "vision".into(),
        };
        let mut picker = Picker {
            route: route.clone(),
            sources: Vec::new(),
            pending: Some(Pending {
                request_id: 9,
                expected: Expected::Sources,
            }),
            preview: None,
            error: None,
        };
        let mut reply = ScreenContextReply {
            request_id: 8,
            route: route.clone(),
            result: Ok(ScreenContextData::Sources(Vec::new())),
        };

        assert!(picker.take_expected(&reply).is_none());
        reply.request_id = 9;
        reply.route.model = "retired".into();
        assert!(picker.take_expected(&reply).is_none());
        reply.route = route;
        assert!(matches!(
            picker.take_expected(&reply),
            Some(Expected::Sources)
        ));
        assert!(picker.take_expected(&reply).is_none());
    }

    #[test]
    fn png_header_must_match_the_bounded_declared_extent() {
        let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\x08\0\0\0\x04\0\x08".to_vec();
        assert_eq!(check_png_header(&header, 2048, 1024), Ok(()));
        assert_eq!(
            check_png_header(&header, 2047, 1024),
            Err(ScreenContextFailure::Unavailable)
        );
        header[19] = 1;
        assert_eq!(
            check_png_header(&header, 2049, 1024),
            Err(ScreenContextFailure::PreviewTooLarge)
        );
    }
}

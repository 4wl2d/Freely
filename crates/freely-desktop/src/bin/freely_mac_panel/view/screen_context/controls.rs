use super::{Action, Expected, Preview, Region, ScreenPicker};
use crate::appearance::colors;
use crate::view::{
    sharing_control as control, sharing_text, text, AccessibilityFrame, PanelView, Target,
};
use freely_mac_host::protocol::{MeetingLanguage, ScreenContextFailure};
use gpui::{
    canvas, div, img, outline, point, prelude::*, px, rgb, size, App, BorderStyle, Bounds, Context,
    DispatchPhase, Div, HitboxBehavior, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, Pixels, Point, WeakEntity,
};
use std::sync::Arc;

pub(super) fn fitted_image(viewport: Bounds<Pixels>, width: u32, height: u32) -> Bounds<Pixels> {
    let aspect = width as f32 / height as f32;
    let width = viewport.size.width.min(viewport.size.height * aspect);
    let height = width / aspect;
    Bounds::new(
        point(
            viewport.origin.x + (viewport.size.width - width) / 2.0,
            viewport.origin.y + (viewport.size.height - height) / 2.0,
        ),
        size(width, height),
    )
}

pub(super) fn display_point(
    image: Bounds<Pixels>,
    cursor: Point<Pixels>,
    extent: [i32; 2],
) -> [i32; 2] {
    [
        (((cursor.x - image.origin.x) / image.size.width).clamp(0.0, 1.0) * extent[0] as f32)
            .round() as i32,
        (((cursor.y - image.origin.y) / image.size.height).clamp(0.0, 1.0) * extent[1] as f32)
            .round() as i32,
    ]
}

fn update_region(
    view: &WeakEntity<PanelView>,
    preview: &str,
    cx: &mut App,
    edit: impl FnOnce(&mut Region) -> bool,
) {
    let _ = view.update(cx, |view, cx| {
        if view.screen_picker.edit_region(preview, edit) {
            cx.notify();
            cx.stop_propagation();
        }
    });
}

fn region_editor(preview: &Preview, region: &Region, cx: &Context<PanelView>) -> impl IntoElement {
    let view = cx.entity().downgrade();
    let preview_id = preview.id.clone();
    let keyboard_id = preview.id.clone();
    let [x, y, width, height] = region.rect();
    let extent = region.extent;
    let (image_width, image_height) = (preview.width, preview.height);

    div()
        .id("screen-region-editor")
        .relative()
        .flex_none()
        .w_full()
        .h(px(192.0))
        .tab_index(0)
        .focus(|style| style.shadow(colors().focus_ring()))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
            let key = &event.keystroke;
            if key.modifiers.platform || key.modifiers.alt || key.modifiers.control {
                return;
            }
            let delta = match key.key.as_str() {
                "left" => [-1, 0],
                "right" => [1, 0],
                "up" => [0, -1],
                "down" => [0, 1],
                _ => return,
            };
            if view.screen_picker.edit_region(&keyboard_id, |region| {
                region.move_or_resize(delta, key.modifiers.shift)
            }) {
                cx.stop_propagation();
                cx.notify();
            }
        }))
        .child(
            img(Arc::clone(&preview.image))
                .object_fit(ObjectFit::Contain)
                .size_full(),
        )
        .child(
            canvas(
                move |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |bounds, hitbox, window, _| {
                    let image = fitted_image(bounds, image_width, image_height);
                    if image.size.width <= px(0.0) || image.size.height <= px(0.0) {
                        return;
                    }
                    window.paint_quad(outline(
                        Bounds::new(
                            point(
                                image.origin.x + image.size.width * (x as f32 / extent[0] as f32),
                                image.origin.y + image.size.height * (y as f32 / extent[1] as f32),
                            ),
                            size(
                                image.size.width * (width as f32 / extent[0] as f32),
                                image.size.height * (height as f32 / extent[1] as f32),
                            ),
                        ),
                        rgb(0x799fff),
                        BorderStyle::Solid,
                    ));

                    let down_view = view.clone();
                    let down_id = preview_id.clone();
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble
                            && event.button == MouseButton::Left
                            && hitbox.is_hovered(window)
                            && image.contains(&event.position)
                        {
                            let position = display_point(image, event.position, extent);
                            update_region(&down_view, &down_id, cx, |region| {
                                region.anchor = position;
                                region.edge = position;
                                region.dragging = true;
                                true
                            });
                        }
                    });
                    let move_view = view.clone();
                    let move_id = preview_id.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble && event.dragging() {
                            let position = display_point(image, event.position, extent);
                            update_region(&move_view, &move_id, cx, |region| {
                                if !region.dragging {
                                    return false;
                                }
                                region.edge = position;
                                true
                            });
                        }
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                            let position = display_point(image, event.position, extent);
                            update_region(&view, &preview_id, cx, |region| {
                                if !region.dragging {
                                    return false;
                                }
                                region.edge = position;
                                region.dragging = false;
                                true
                            });
                        }
                    });
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
}

pub(crate) fn render(
    state: &ScreenPicker,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let content = div().flex().flex_col().gap_2();
    let Some(picker) = &state.picker else {
        return content;
    };
    let tr = |english, russian| text(language, english, russian);
    let pending = picker.pending.as_ref().map(|pending| &pending.expected);
    let source_actions =
        picker.sources_available() && picker.region.is_none() && !picker.review_automatic;
    content
        .child(
            div()
                .text_sm()
                .text_color(rgb(colors().muted))
                .child(tr("Recipient of the image", "Получатель кадра")),
        )
        .child(sharing_text(
            accessibility,
            Target::ScreenRecipient,
            tr("Recipient of the image", "Получатель кадра"),
            format!("{} · {}", picker.route.provider, picker.route.model),
        ))
        .child(if picker.retry.is_some() {
            tr(
                "Review a new frame to retry the original question.",
                "Проверьте новый кадр для повтора исходного вопроса.",
            )
        } else {
            tr(
                "Review the frame, write your question, then choose Send once.",
                "Проверьте кадр, введите вопрос и нажмите «Отправить один кадр».",
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when(pending.is_none() && picker.preview.is_none(), |actions| {
                    actions.child(control(
                        cx,
                        accessibility,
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
                            accessibility,
                            "screen-permission",
                            tr("Request screen access", "Запросить доступ к экрану"),
                            false,
                            Action::RequestPermission,
                        ))
                    },
                )
                .child(control(
                    cx,
                    accessibility,
                    "screen-close",
                    tr("Close and revoke", "Закрыть и отозвать"),
                    false,
                    Action::Close,
                )),
        )
        .when_some(pending, |content, pending| {
            let message = match pending {
                Expected::Sources => tr("Looking for sources…", "Ищем источники…"),
                Expected::Permission => tr("Waiting for screen access…", "Ожидаем разрешение…"),
                Expected::Preview { .. } => tr("Preparing preview…", "Готовим предпросмотр…"),
                Expected::Sent => tr("Sending one frame…", "Отправляем один кадр…"),
                Expected::Automatic => tr("Enabling automatic screen context…", "Включаем автоматический контекст экрана…"),
            };
            content.child(sharing_text(accessibility, Target::ScreenNotice,
                tr("Screen context", "Контекст экрана"), message.to_owned()))
        })
        .when_some(picker.error, |content, error| {
            content.child(sharing_text(accessibility, Target::ScreenNotice,
                tr("Screen context", "Контекст экрана"), error_label(error, language).to_owned())
                .text_color(rgb(colors().danger)))
        })
        .when_some(picker.preview.as_ref(), |content, preview| {
            content
                .when_some(
                    picker
                        .sources
                        .iter()
                        .find(|source| source.id == preview.source),
                    |content, source| {
                        let mut selection = format!(
                            "{} · {}", tr("Selected source", "Выбранный источник"), source.label
                        );
                        if let Some([x, y, width, height]) = preview.crop.or_else(|| picker.region.as_ref().map(Region::rect)) {
                            selection.push_str(&format!(" · {} · {width} × {height} · {x}, {y}",
                                tr("Display region", "Область дисплея")));
                        }
                        content.child(sharing_text(accessibility, Target::ScreenSelection,
                            tr("Screen context", "Контекст экрана"), selection))
                    },
                )
                .when_some(picker.region.as_ref(), |content, region| {
                    content
                        .child(sharing_text(accessibility, Target::ScreenNotice,
                            tr("Display region", "Область дисплея"), tr(
                            "Drag on the preview. Arrow keys move the region. Shift and arrows resize it.",
                            "Выделите область на кадре. Стрелки перемещают область. Shift и стрелки меняют размер.",
                        ).to_owned()))
                        .child(region_editor(preview, region, cx))
                        .when_some(region.accepted_crop(), |content, crop| {
                            content.child(control(
                                cx,
                                accessibility,
                                "screen-preview-region",
                                tr("Preview region", "Предпросмотр области"),
                                true,
                                Action::PreviewRegion { preview: preview.id.clone(), crop },
                            ))
                        })
                        .child(control(
                            cx,
                            accessibility,
                            "screen-cancel-region",
                            tr("Cancel region", "Отменить выбор области"),
                            false,
                            Action::CancelRegion(preview.id.clone()),
                        ))
                })
                .when(picker.region.is_none(), |content| {
                    content.child(img(Arc::clone(&preview.image)).flex_none().w_full().h(px(192.0)))
                })
                .when(picker.region.is_none() && !picker.review_automatic, |content| {
                    let display = picker.sources.iter().any(|source| {
                        source.id == preview.source && source.display_size_points.is_some()
                    });
                    let (label, send) = if picker.retry.is_some() {
                        (
                            tr("Retry with this frame", "Повторить с этим кадром"),
                            Action::RetryOnce(preview.id.clone()),
                        )
                    } else {
                        (
                            tr("Send once with question", "Отправить один кадр с вопросом"),
                            Action::SendOnce(preview.id.clone()),
                        )
                    };
                    content
                        .when(display && preview.crop.is_none(), |content| {
                            content.child(control(cx, accessibility, "screen-choose-region",
                                tr("Choose region", "Выбрать область"),
                                false, Action::ChooseRegion(preview.id.clone())))
                        })
                        .child(control(cx, accessibility, "screen-send-once", label, true, send))
                        .when(picker.retry.is_none(), |content| {
                            content.child(control(cx, accessibility, "screen-review-automatic",
                                tr("Automatic screen context", "Автоматический контекст экрана"),
                                false, Action::ReviewAutomatic(preview.id.clone())))
                        })
                })
                .when(picker.review_automatic, |content| {
                    content
                        .child(sharing_text(accessibility, Target::ScreenNotice,
                            tr("Automatic screen context", "Автоматический контекст экрана"), tr(
                            "Questions referring to the screen can send a fresh frame of this source to the model above. This also applies when automatic answers are enabled.",
                            "Для вопросов об экране эта модель может получать новый кадр выбранного источника. Это относится и к автоматическим ответам, если они включены.",
                        ).to_owned()))
                        .child(control(cx, accessibility, "screen-enable-automatic",
                            tr("Enable automatic screen context", "Включить автоматический контекст экрана"),
                            true, Action::EnableAutomatic(preview.id.clone())))
                        .child(control(cx, accessibility, "screen-cancel-automatic",
                            tr("Back to preview", "Назад к предпросмотру"),
                            false, Action::CancelAutomaticReview))
                })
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
                        content.child(sharing_text(accessibility, Target::ScreenNotice,
                            tr("Screen context", "Контекст экрана"), tr("No sources available.", "Нет доступных источников.").to_owned()))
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
                        || matches!(pending, Some(Expected::Preview { source: id, .. }) if id == &source.id);
                    control(
                        cx,
                        accessibility,
                        format!("screen-source-{index}"),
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

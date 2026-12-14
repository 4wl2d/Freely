use super::authentication;
use super::{Action, Authentication, CustomAnswers, Failure, Review, Status, MODELS_PER_PAGE};
use crate::appearance::{scaled_length, PANEL_GAP};
use crate::appearance::{ENDPOINT_FIELD_HEIGHT, ENDPOINT_LABEL_WIDTH, PROFILE_ROW_HEIGHT};
use crate::native::provider_fields::{Field, ProviderFields};
use crate::view::{option, text, PanelView};
use crate::Message;
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{div, prelude::*, px, Context, Div, ElementId, SharedString, Stateful};

pub(crate) fn control(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    action: Action,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    option(id, label, selected).on_click(cx.listener(move |view, _, _, _| {
        let _ = view.send.send(Message::CustomAnswer(action));
    }))
}

fn field_row(
    label: &'static str,
    id: &'static str,
    action: Action,
    cx: &Context<PanelView>,
) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(scaled_length(ENDPOINT_FIELD_HEIGHT))
        .child(
            control(id, label, false, action, cx)
                .w(scaled_length(ENDPOINT_LABEL_WIDTH - 8.0))
                .text_sm(),
        )
}

pub(crate) fn render(
    panel: &CustomAnswers,
    language: MeetingLanguage,
    fields: &ProviderFields,
    cx: &Context<PanelView>,
) -> Div {
    if let Status::Reviewing(review) = &panel.status {
        return render_review(review, panel.revision, language, cx);
    }
    let tr = |english, russian| text(language, english, russian);
    let editable = !panel.busy() && !panel.needs_reload();
    div().flex().flex_col().flex_1().min_h_0().gap(px(PANEL_GAP))
        // These rows match the AppKit fields shared with cloud speech.
        .child(div().flex().flex_none().items_center().h(scaled_length(PROFILE_ROW_HEIGHT)).gap_2()
            .child(control("custom-answer-api-key", tr("API key", "Ключ API"), panel.authentication == Some(Authentication::ApiKey), Action::SetAuthentication(Authentication::ApiKey), cx))
            .child(control("custom-answer-no-key", tr("No key", "Без ключа"), panel.authentication == Some(Authentication::NoKey), Action::SetAuthentication(Authentication::NoKey), cx)))
        .child(fields.body("custom-answer-details")
        .child(fields.row(Field::Model, field_row(tr("Exact model ID", "Точный ID модели"), "custom-answer-model-field", Action::FocusModel, cx)))
        .child(if panel.authentication == Some(Authentication::ApiKey) {
            fields.row(Field::Key, field_row(tr("API key", "Ключ API"), "custom-answer-key-field", Action::SetAuthentication(Authentication::ApiKey), cx))
        } else {
            fields.row(Field::Key, div().flex_none().h(scaled_length(ENDPOINT_FIELD_HEIGHT)))
        })
        .child(fields.row(Field::Route, field_row(tr("Server address", "Адрес сервера"), "custom-answer-address-field", Action::FocusAddress, cx)))
        .child(div().flex().flex_col().flex_none().gap_2()
            .child(div().text_sm().child(tr(
                "Use the server’s API base address. Load models to see the exact IDs available at that address.",
                "Укажите базовый адрес API сервера. Загрузите модели, чтобы увидеть доступные по этому адресу точные ID.",
            )))
            .when_some(status_label(&panel.status, language), |body, notice| body.child(div().text_sm().child(notice)))
            .when_some(panel.catalogue.as_ref().filter(|_| editable), |body, catalogue| {
                let start = catalogue.page * MODELS_PER_PAGE;
                let pages = catalogue.models.len().div_ceil(MODELS_PER_PAGE);
                body.children(catalogue.models.iter().enumerate().skip(start).take(MODELS_PER_PAGE).map(|(index, id)| {
                    control(("custom-answer-catalogue-model", index), id.clone(), false,
                        Action::ChooseModel { revision: panel.revision, index }, cx)
                }))
                .when(pages > 1, |body| body.child(div().flex().flex_wrap().gap_2().items_center()
                    .when(catalogue.page > 0, |row| row.child(control("custom-answer-previous-models", tr("Previous", "Назад по списку"), false, Action::PageUp, cx)))
                    .child(format!("{} / {}", catalogue.page + 1, pages))
                    .when(catalogue.page + 1 < pages, |row| row.child(control("custom-answer-next-models", tr("Next", "Дальше по списку"), false, Action::PageDown, cx))))
                )
            }))
        .child(div().flex().flex_none().flex_wrap().gap_2()
            .when(editable, |actions| {
                actions.child(control("custom-answer-models", tr("Load models", "Загрузить модели"), false, Action::LoadModels, cx))
                    .child(control("custom-answer-review", tr("Review test", "Перейти к проверке"), true, Action::Review, cx))
                    .when(panel.saved.is_some(), |actions| actions.child(control("custom-answer-disconnect", tr("Disconnect", "Отключить"), false, Action::Disconnect, cx)))
            })
            .when(!matches!(panel.status, Status::Saving { .. }), |actions| {
                actions.child(control("custom-answer-back", tr("Back", "Назад"), false, Action::Close, cx))
            })))
}

fn render_review(
    review: &Review,
    revision: u64,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| text(language, english, russian);
    div().flex().flex_col().flex_1().min_h_0().gap_3()
        .child(div().id("custom-answer-review-details").flex().flex_col().flex_1().min_h_0().gap_2().overflow_y_scroll()
            .child(div().text_xl().child(tr("Send a test request?", "Отправить пробный запрос?")))
            .child(div().id("custom-answer-recipient").min_w_0().overflow_x_scroll().child(review.settings.endpoint.base_url.clone()))
            .child(div().child(format!("{} · {}", tr("Model", "Модель"), review.settings.model)))
            .child(div().child(match authentication(&review.settings.endpoint) {
                Authentication::ApiKey => tr("This server receives the API key you selected.", "Сервер получит выбранный ключ API."),
                Authentication::NoKey => tr("Authentication · No key", "Авторизация · Без ключа"),
            }))
            .child(div().text_sm().child(tr(
                "Freely sends a short synthetic prompt. The server may charge for the request.",
                "Freely отправит короткий синтетический запрос. Сервер может взимать за него плату.",
            )))
            .child(div().text_sm().child(tr(
                "Text answers send your question and selected meeting context to this server.",
                "Для текстовых ответов сервер получит ваш вопрос и выбранный контекст встречи.",
            ))))
        .child(div().flex().flex_none().flex_wrap().gap_2()
            .child(control("custom-answer-send-test", tr("Send test and save", "Отправить тест и сохранить"), true, Action::ConfirmTest(revision), cx))
            .child(control("custom-answer-edit", tr("Edit connection", "Изменить подключение"), false, Action::Edit(revision), cx)))
}

fn status_label(status: &Status, language: MeetingLanguage) -> Option<&'static str> {
    let tr = |english, russian| text(language, english, russian);
    Some(match status {
        Status::Editing | Status::Reviewing(_) => return None,
        Status::LoadingModels => tr("Loading models…", "Загружаем модели…"),
        Status::Verifying => tr("Checking the connection…", "Проверяем подключение…"),
        Status::Saving { .. } => tr("Saving…", "Сохраняем…"),
        Status::Saved => tr("Answer settings saved.", "Настройки ответов сохранены."),
        Status::CleanupWarning => tr(
            "An unused answer key remains in Keychain.",
            "Неиспользуемый ключ ответов остался в Связке ключей.",
        ),
        Status::Reload => tr(
            "Hide and reopen Freely to confirm the saved answer route.",
            "Скройте и снова откройте Freely, чтобы подтвердить подключение для ответов.",
        ),
        Status::Error(error) => match error {
            Failure::Address => tr(
                "Enter a full HTTPS API base address or a loopback HTTP address.",
                "Укажите полный HTTPS-адрес API или локальный адрес HTTP.",
            ),
            Failure::Authentication => tr("Choose how to connect.", "Выберите способ подключения."),
            Failure::Key => tr("Enter the API key for this address.", "Введите ключ API для этого адреса."),
            Failure::Model => tr("Enter an exact model ID.", "Введите точный ID модели."),
            Failure::ModelUnavailable => tr(
                "The catalogue did not include this exact model ID. Reload the models and choose one again.",
                "В каталоге нет этого точного ID. Обновите список и выберите модель снова.",
            ),
            Failure::Catalogue => tr("Could not load the model catalogue.", "Не удалось загрузить каталог моделей."),
            Failure::Verification => tr("Could not verify the exact model on this server.", "Не удалось проверить точную модель на этом сервере."),
            Failure::Vault => tr("Could not access the answer key in Keychain.", "Не удалось получить доступ к ключу в Связке ключей."),
            Failure::Publication => tr("The custom answer settings could not be saved.", "Не удалось сохранить настройки ответов."),
            Failure::Worker => tr("Could not start the connection check.", "Не удалось начать проверку подключения."),
        },
    })
}

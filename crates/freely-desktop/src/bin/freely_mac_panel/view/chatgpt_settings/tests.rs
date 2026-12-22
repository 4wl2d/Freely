use super::editor::PAGE_SIZE;
use super::*;

const AUTHORIZATION: &str = "https://auth.openai.com/api/accounts/authorize?state=example";

fn signing_in() -> (ChatGptSettingsPanel, u64) {
    let mut panel = ChatGptSettingsPanel {
        open: true,
        ..ChatGptSettingsPanel::default()
    };
    let Some(PanelEvent::ChatGptSettings { request_id, .. }) = panel.action(Action::NewAccount)
    else {
        panic!("expected a sign-in request");
    };
    (panel, request_id)
}

fn browser(url: &str) -> Event {
    Event::BrowserAuthorization { url: url.into() }
}

#[test]
fn an_old_registration_prompt_cannot_act_after_refresh() {
    for delayed in [Action::ResumePending, Action::RemovePendingRegistration] {
        let mut panel = ChatGptSettingsPanel::default();
        let state = || Event::State {
            account_ids: vec![],
            registration_pending: true,
            signed_build_required: false,
            selected: None,
        };
        let Some(PanelEvent::ChatGptSettings { request_id, .. }) = panel.action(Action::Open)
        else {
            panic!("initial inspect")
        };
        panel.received(request_id, state(), true);
        let Some(PanelEvent::ChatGptSettings {
            request_id: refreshed,
            ..
        }) = panel.action(Action::Refresh)
        else {
            panic!("refresh")
        };
        panel.received(refreshed, state(), true);
        assert!(panel.action(delayed(request_id)).is_none());
        assert!(matches!(
            panel.action(Action::ResumePending(refreshed)),
            Some(PanelEvent::ChatGptSettings {
                command: Command::ResumePending,
                ..
            })
        ));
    }
}

#[test]
fn only_the_current_busy_reply_releases_inspect_for_retry() {
    let mut panel = ChatGptSettingsPanel::default();
    let Some(PanelEvent::ChatGptSettings {
        request_id: id,
        command: Command::Inspect,
    }) = panel.action(Action::Open)
    else {
        panic!("expected the initial inspect request");
    };
    let busy = || Event::Failed {
        message: WireFailure::PlanFinishing,
    };
    assert!(matches!(
        panel.received(id + 1, busy(), true),
        Received::Ignored
    ));
    assert!(panel.action(Action::Refresh).is_none());
    assert!(matches!(
        panel.received(id, busy(), true),
        Received::Updated
    ));
    assert!(matches!(
        panel.notice,
        Some(Notice::Failed(Failure::PlanFinishing))
    ));
    assert!(matches!(
        panel.action(Action::Refresh),
        Some(PanelEvent::ChatGptSettings { request_id, command: Command::Inspect }) if request_id > id
    ));
}

#[test]
fn only_the_visible_current_sign_in_opens_the_browser_once() {
    let (mut panel, id) = signing_in();
    assert!(matches!(
        panel.received(id + 1, browser(AUTHORIZATION), true),
        Received::Ignored
    ));
    assert!(matches!(
        panel.received(id, browser(AUTHORIZATION), true),
        Received::OpenBrowser(_)
    ));
    assert!(matches!(
        panel.received(id, browser(AUTHORIZATION), true),
        Received::Ignored
    ));
    assert!(matches!(
        panel.action(Action::Back),
        Some(PanelEvent::CloseChatGptSettings)
    ));
    assert!(matches!(
        panel.received(id, browser(AUTHORIZATION), true),
        Received::Ignored
    ));
    assert!(matches!(
        panel.action(Action::Open),
        Some(PanelEvent::ChatGptSettings { request_id, .. }) if request_id > id
    ));
}

#[test]
fn cancellation_and_invisible_authorization_use_the_active_request_id() {
    let (mut panel, id) = signing_in();
    assert!(matches!(
        panel.action(Action::CancelSignIn(id)),
        Some(PanelEvent::ChatGptSettings { request_id, command: Command::CancelPending }) if request_id == id
    ));
    assert!(matches!(
        panel.received(id, browser(AUTHORIZATION), true),
        Received::Ignored
    ));
    let (mut panel, id) = signing_in();
    let Received::Send(event) = panel.received(id, browser(AUTHORIZATION), false) else {
        panic!("an invisible authorization must be cancelled");
    };
    assert!(matches!(
        *event,
        PanelEvent::ChatGptSettings { request_id, command: Command::CancelPending } if request_id == id
    ));
}

#[test]
fn a_failed_browser_launch_cancels_the_exact_listener_and_retains_recovery() {
    let (mut panel, id) = signing_in();
    assert!(matches!(
        panel.received(id, browser(AUTHORIZATION), true),
        Received::OpenBrowser(_)
    ));
    assert!(panel.browser_unavailable(id + 1).is_none());
    assert!(matches!(
        panel.browser_unavailable(id),
        Some(PanelEvent::ChatGptSettings { request_id, command: Command::CancelPending })
            if request_id == id
    ));
    assert!(panel.browser_unavailable(id).is_none());
    assert!(matches!(
        panel.received(id, Event::Cancelled, true),
        Received::Send(_)
    ));
    assert!(matches!(panel.notice, Some(Notice::BrowserUnavailable)));
}

#[test]
fn authorization_url_is_pinned_to_the_chatgpt_browser_endpoint() {
    assert!(authorization_url(AUTHORIZATION).is_some());
    for url in [
        "http://auth.openai.com/api/accounts/authorize",
        "https://auth.openai.com.example/api/accounts/authorize",
        "https://auth.openai.com:8443/api/accounts/authorize",
        "https://user@auth.openai.com/api/accounts/authorize",
        "https://auth.openai.com/api/accounts/oauth/token",
    ] {
        assert!(authorization_url(url).is_none());
    }
}

#[test]
fn unknown_helper_failures_are_not_displayed_or_used_for_control_flow() {
    assert!(matches!(
        Failure::from(WireFailure::Other("untrusted error detail".into())),
        Failure::Other
    ));
    assert!(matches!(
        Failure::from(WireFailure::SessionExpired),
        Failure::SignInRequired
    ));
    assert!(matches!(
        Failure::from(WireFailure::SelectionChanged),
        Failure::Changed
    ));
}

#[test]
fn keychain_retry_requires_a_vault_failure_for_the_focused_account() {
    let mut panel = ChatGptSettingsPanel {
        open: true,
        accounts: vec!["first".into(), "second".into()],
        focused_account: Some("first".into()),
        ..Default::default()
    };
    let retry = |id: &str| Action::ForAccount(id.into(), AccountAction::RequestKeychainAccess);
    assert!(panel.action(retry("first")).is_none());
    let Some(PanelEvent::ChatGptSettings { request_id, .. }) =
        panel.action(Action::Profile("first".into()))
    else {
        panic!("expected a profile check");
    };
    panel.received(
        request_id,
        Event::Failed {
            message: WireFailure::Vault,
        },
        true,
    );
    assert!(panel.action(retry("second")).is_none());
    assert!(matches!(
        panel.action(retry("first")),
        Some(PanelEvent::ChatGptSettings {
            command: Command::RequestKeychainAccess { account_id }, ..
        }) if account_id == "first"
    ));
    assert!(panel.action(retry("first")).is_none());
}

#[test]
fn changing_pages_cannot_test_a_model_from_the_previous_page() {
    let mut panel = ChatGptSettingsPanel {
        open: true,
        focused_account: Some("account".into()),
        profile: Some(Profile {
            permission: true,
            approved: true,
        }),
        catalog: Some(
            (0..=PAGE_SIZE)
                .map(|index| ChatGptSettingsModel {
                    slug: format!("model-{index}"),
                    display_name: format!("Model {index}"),
                })
                .collect(),
        ),
        ..Default::default()
    };
    let scoped = |action| Action::ForAccount("account".into(), action);
    // After a reload the saved selection leads the list.
    let models = panel.catalog.take().unwrap();
    panel.selected = Some(ChatGptSettingsSelection {
        account_id: "account".into(),
        model_slug: format!("model-{PAGE_SIZE}"),
    });
    let Some(PanelEvent::ChatGptSettings { request_id, .. }) =
        panel.action(scoped(AccountAction::Catalog))
    else {
        panic!("expected a catalog request");
    };
    panel.received(
        request_id,
        Event::Catalog {
            account_id: "account".into(),
            models,
        },
        true,
    );
    assert!(panel.on_current_page(&format!("model-{PAGE_SIZE}")));
    assert_eq!(panel.model, Some(format!("model-{PAGE_SIZE}")));
    panel.action(scoped(AccountAction::Model("model-0".into())));
    panel.action(scoped(AccountAction::Page(1)));
    assert!(panel.model.is_none());
    // A queued click on the old page cannot restore the old target.
    panel.action(scoped(AccountAction::Model("model-0".into())));
    assert!(panel
        .action(scoped(AccountAction::Verify("model-0".into())))
        .is_none());
    let slug = format!("model-{}", PAGE_SIZE - 1);
    panel.action(scoped(AccountAction::Model(slug.clone())));
    assert!(matches!(
        panel.action(scoped(AccountAction::Verify(slug.clone()))),
        Some(PanelEvent::ChatGptSettings {
            command: Command::VerifyAndSelect { model_slug, .. }, ..
        }) if model_slug == slug
    ));
}

#[test]
fn delayed_plan_verification_cannot_switch_the_approved_model() {
    let mut panel = ChatGptSettingsPanel {
        open: true,
        focused_account: Some("account".into()),
        profile: Some(Profile {
            permission: true,
            approved: true,
        }),
        catalog: Some(
            ["first", "second"]
                .into_iter()
                .map(|slug| ChatGptSettingsModel {
                    slug: slug.into(),
                    display_name: slug.into(),
                })
                .collect(),
        ),
        model: Some("first".into()),
        ..Default::default()
    };
    let delayed = Action::ForAccount("account".into(), AccountAction::Verify("first".into()));
    panel.action(Action::ForAccount(
        "account".into(),
        AccountAction::Model("second".into()),
    ));
    assert!(panel.action(delayed).is_none());
    assert!(panel.pending.is_none());
}

#[test]
fn retained_plan_approval_cannot_switch_accounts() {
    let mut panel = ChatGptSettingsPanel {
        open: true,
        focused_account: Some("first".into()),
        profile: Some(Profile {
            permission: true,
            approved: false,
        }),
        ..Default::default()
    };
    let delayed = Action::ForAccount("first".into(), AccountAction::Approve);
    panel.focused_account = Some("second".into());
    assert!(panel.action(delayed).is_none());
    assert!(panel.pending.is_none());
}

#[test]
fn rejected_plan_stops_offering_stale_verification_but_keeps_reconnect() {
    let id = "approved-account";
    let scoped = |action| Action::ForAccount(id.into(), action);
    for failure in [
        WireFailure::SessionExpired,
        WireFailure::ReauthorizationRequired,
        WireFailure::SignInRequired,
    ] {
        let mut panel = ChatGptSettingsPanel {
            open: true,
            accounts: vec![id.into()],
            selected: Some(ChatGptSettingsSelection {
                account_id: id.into(),
                model_slug: "model".into(),
            }),
            focused_account: Some(id.into()),
            profile: Some(Profile {
                permission: true,
                approved: true,
            }),
            catalog: Some(vec![ChatGptSettingsModel {
                slug: "model".into(),
                display_name: "Model".into(),
            }]),
            model: Some("model".into()),
            ..Default::default()
        };
        let verify = scoped(AccountAction::Verify("model".into()));
        let Some(PanelEvent::ChatGptSettings { request_id, .. }) = panel.action(verify.clone())
        else {
            panic!("expected a verification request")
        };
        panel.received(request_id, Event::Failed { message: failure }, true);
        assert!(panel.rejected());
        assert_eq!(panel.selected().unwrap().model_slug, "model");
        assert!(!panel.plan_approved());
        assert!(panel.catalog.is_none());
        assert!(panel.action(verify).is_none());
        assert!(matches!(
            panel.action(scoped(AccountAction::Reauthorize)),
            Some(PanelEvent::ChatGptSettings {
                command: Command::Reauthorize { account_id }, ..
            }) if account_id == id
        ));
    }
}

#[test]
fn an_unverified_helper_cannot_start_login_or_revoke_an_account() {
    let mut panel = ChatGptSettingsPanel::default();
    panel.action(Action::Open);
    panel.received(
        panel.sequence,
        Event::State {
            account_ids: vec!["account".into()],
            registration_pending: false,
            signed_build_required: true,
            selected: Some(ChatGptSettingsSelection {
                account_id: "account".into(),
                model_slug: "saved".into(),
            }),
        },
        true,
    );
    assert!(panel.rejected());
    assert!(panel.action(Action::NewAccount).is_none());
    assert!(panel.action(Action::Profile("account".into())).is_none());
    let scoped = |action| Action::ForAccount("account".into(), action);
    assert!(panel.action(scoped(AccountAction::Reauthorize)).is_none());
    assert!(panel.action(scoped(AccountAction::Disconnect)).is_none());
}

#[test]
fn refresh_after_hide_does_not_reuse_request_ids_or_restore_denied_access() {
    let saved = ChatGptPlanAnswerSettings {
        account_id: uuid::Uuid::new_v4(),
        model_slug: "verified".into(),
    };
    let mut panel = ChatGptSettingsPanel::new(Some(saved.clone()));
    panel.action(Action::Open);
    panel.rejected = true;
    let old_id = panel.sequence;
    panel = panel.reload(Some(saved));
    panel.action(Action::Open);
    assert!(panel.sequence > old_id);
    assert!(panel.rejected());
    assert!(!panel.reload(None).rejected());
}

#[test]
fn only_the_exact_failed_route_needs_reverification() {
    let saved = ChatGptSettingsSelection {
        account_id: "first".into(),
        model_slug: "saved".into(),
    };
    let check = |id: &str, slug: &str| Operation::Verify {
        account_id: id.into(),
        slug: slug.into(),
    };
    assert!(!check("second", "saved").rejects(&saved, Failure::SignInRequired));
    assert!(!check("first", "other").rejects(&saved, Failure::ModelUnavailable));
    assert!(check("first", "other").rejects(&saved, Failure::SignInRequired));
    assert!(!check("first", "saved").rejects(&saved, Failure::RateLimited));
    assert!(check("first", "saved").rejects(&saved, Failure::AccessDenied));
}

#[test]
fn selecting_a_model_requires_the_account_approval_and_its_exact_catalog_entry() {
    let id = "saved-account";
    let slug = "plan:Meeting\u{301}/v1";
    let mut panel = ChatGptSettingsPanel {
        open: true,
        accounts: vec![id.into()],
        ..ChatGptSettingsPanel::default()
    };
    let account = |approved| Event::Account {
        account_id: id.into(),
        display_name: None,
        email: None,
        plan_permission_granted: true,
        plan_use_approved: approved,
    };
    let Some(PanelEvent::ChatGptSettings {
        request_id,
        command: Command::Profile { .. },
    }) = panel.action(Action::Profile(id.into()))
    else {
        panic!("expected profile request");
    };
    assert!(matches!(
        panel.received(request_id, account(false), true),
        Received::Updated
    ));
    let scoped = |action| Action::ForAccount(id.into(), action);
    assert!(panel.action(scoped(AccountAction::Catalog)).is_none());
    let Some(PanelEvent::ChatGptSettings {
        request_id,
        command: Command::ApprovePlanUse { .. },
    }) = panel.action(scoped(AccountAction::Approve))
    else {
        panic!("expected approval request");
    };
    assert!(matches!(
        panel.received(request_id, account(true), true),
        Received::Updated
    ));
    let Some(PanelEvent::ChatGptSettings {
        request_id,
        command: Command::Catalog { .. },
    }) = panel.action(scoped(AccountAction::Catalog))
    else {
        panic!("expected catalog request");
    };
    let catalog = |account_id: &str| Event::Catalog {
        account_id: account_id.into(),
        models: [slug, "another"]
            .map(|slug| ChatGptSettingsModel {
                slug: slug.into(),
                display_name: "Meeting".into(),
            })
            .to_vec(),
    };
    assert!(matches!(
        panel.received(request_id, catalog("other-account"), true),
        Received::Ignored
    ));
    assert!(matches!(
        panel.received(request_id, catalog(id), true),
        Received::Updated
    ));
    // The model ChatGPT lists first is chosen, and only a listed one can
    // take its place.
    assert_eq!(panel.model.as_deref(), Some(slug));
    panel.action(scoped(AccountAction::Model("plan:Meeting/v1".into())));
    assert_eq!(panel.model.as_deref(), Some(slug));
    assert!(panel
        .action(scoped(AccountAction::Verify("another".into())))
        .is_none());
    let Some(PanelEvent::ChatGptSettings {
        request_id,
        command:
            Command::VerifyAndSelect {
                account_id,
                model_slug,
            },
    }) = panel.action(scoped(AccountAction::Verify(slug.into())))
    else {
        panic!("expected verification request");
    };
    assert_eq!(account_id, id);
    assert_eq!(model_slug.as_bytes(), slug.as_bytes());
    assert!(
        panel.action(Action::Back).is_none(),
        "Back cannot drop a pending save receipt"
    );
    assert!(matches!(
        panel.received(
            request_id,
            Event::Selected {
                saved: ChatGptSettingsSelection {
                    account_id,
                    model_slug: "other-model".into(),
                },
                cleanup_failed: true,
                retired_custom_answer: None,
            },
            true
        ),
        Received::Ignored
    ));
    assert!(panel.selected().is_none());
    panel.rejected = true;
    assert!(matches!(
        panel.received(
            request_id,
            Event::Selected {
                saved: ChatGptSettingsSelection {
                    account_id: id.into(),
                    model_slug,
                },
                cleanup_failed: true,
                retired_custom_answer: None,
            },
            true
        ),
        Received::Selected { .. }
    ));
    assert_eq!(panel.selected().unwrap().model_slug, slug);
    assert!(!panel.rejected());
    assert!(matches!(panel.notice, Some(Notice::CleanupWarning)));
    // The warning stands beside the new connection, not over the old list.
    assert_eq!(panel.step(), Step::Connection);
}

#[test]
fn disconnect_asks_first_and_names_only_the_focused_account() {
    let mut panel = ChatGptSettingsPanel {
        open: true,
        accounts: vec!["first".into(), "second".into()],
        focused_account: Some("first".into()),
        ..Default::default()
    };
    let act = |id: &str, action| Action::ForAccount(id.into(), action);
    assert!(
        panel
            .action(act("first", AccountAction::ConfirmDisconnect))
            .is_none(),
        "nothing was asked"
    );
    assert!(panel
        .action(act("first", AccountAction::Disconnect))
        .is_none());
    assert!(panel
        .action(act("first", AccountAction::CancelDisconnect))
        .is_none());
    assert!(
        panel
            .action(act("first", AccountAction::ConfirmDisconnect))
            .is_none(),
        "the question was withdrawn"
    );
    panel.action(act("first", AccountAction::Disconnect));
    panel.focused_account = Some("second".into());
    assert!(
        panel
            .action(act("second", AccountAction::ConfirmDisconnect))
            .is_none(),
        "the question named another account"
    );
    panel.focused_account = Some("first".into());
    panel.action(act("first", AccountAction::Disconnect));
    assert!(matches!(
        panel.action(act("first", AccountAction::ConfirmDisconnect)),
        Some(PanelEvent::ChatGptSettings {
            command: Command::Disconnect { account_id }, ..
        }) if account_id == "first"
    ));
}

#[test]
fn accounts_show_a_cached_name_or_a_numbered_fallback() {
    use freely_mac_host::protocol::MeetingLanguage;
    let mut panel = ChatGptSettingsPanel::default();
    assert_eq!(
        panel.account_label(0, "first", MeetingLanguage::English),
        ("Account 1".to_owned(), Some("first".to_owned()))
    );
    assert_eq!(
        panel.account_label(1, "second-account-id", MeetingLanguage::Russian),
        ("Аккаунт 2".to_owned(), Some("second-a".to_owned()))
    );
    panel.names.insert(
        "first".into(),
        AccountName {
            display_name: None,
            email: Some("person@example.com".into()),
        },
    );
    assert_eq!(
        panel.account_label(0, "first", MeetingLanguage::English),
        ("person@example.com".to_owned(), None)
    );
    panel.names.insert(
        "first".into(),
        AccountName {
            display_name: Some("Person".into()),
            email: Some("person@example.com".into()),
        },
    );
    assert_eq!(
        panel.account_label(0, "first", MeetingLanguage::English),
        ("Person".to_owned(), Some("person@example.com".to_owned()))
    );
}

/// A saved connection whose account was read and approved.
fn connected() -> ChatGptSettingsPanel {
    let id = "one";
    ChatGptSettingsPanel {
        open: true,
        accounts: vec![id.into(), "two".into()],
        selected: Some(ChatGptSettingsSelection {
            account_id: id.into(),
            model_slug: "saved".into(),
        }),
        focused_account: Some(id.into()),
        profile: Some(Profile {
            permission: true,
            approved: true,
        }),
        ..Default::default()
    }
}

fn models() -> Option<Vec<ChatGptSettingsModel>> {
    Some(vec![ChatGptSettingsModel {
        slug: "saved".into(),
        display_name: "Saved".into(),
    }])
}

#[test]
fn back_undoes_one_step_and_leaves_at_the_first() {
    let mut panel = connected();
    assert_eq!(panel.step(), Step::Connection);
    assert!(!panel.step_back(), "nothing comes before the connection");
    panel.catalog = models();
    assert_eq!(panel.step(), Step::Models);
    assert!(panel.step_back());
    assert_eq!(panel.step(), Step::Connection);
    // Another account leads back to the list, and the list to what is saved.
    panel.focused_account = Some("two".into());
    panel.profile = Some(Profile {
        permission: true,
        approved: false,
    });
    assert_eq!(panel.step(), Step::Approve);
    assert!(panel.step_back());
    assert_eq!(panel.step(), Step::Accounts);
    assert!(panel.step_back());
    assert_eq!(panel.step(), Step::Connection);
    // With nothing saved the list is the first page.
    let mut fresh = ChatGptSettingsPanel {
        selected: None,
        focused_account: None,
        profile: None,
        ..connected()
    };
    assert_eq!(fresh.step(), Step::Accounts);
    assert!(!fresh.step_back());
}

#[test]
fn a_locked_or_expired_sign_in_has_its_own_page() {
    let mut panel = connected();
    panel.profile = None;
    panel.notice = Some(Notice::Failed(Failure::Vault));
    assert_eq!(panel.step(), Step::Keychain);
    panel.notice = None;
    panel.focused_account = Some("two".into());
    panel.profile = Some(Profile {
        permission: false,
        approved: false,
    });
    assert_eq!(panel.step(), Step::SignInAgain);
    panel.signed_build_required = true;
    assert_eq!(panel.step(), Step::Blocked);
    let (panel, _) = signing_in();
    assert_eq!(panel.step(), Step::Browser);
}

#[test]
fn only_a_used_or_a_removed_connection_closes_the_editor() {
    let mut panel = connected();
    assert!(!panel.settled());
    panel.notice = Some(Notice::CleanupWarning);
    assert!(!panel.settled(), "a warning has to be read first");
    panel.notice = Some(Notice::Selected);
    assert!(panel.settled());
    panel.notice = Some(Notice::Disconnected(true));
    assert!(!panel.settled(), "other accounts can still be chosen");
    panel.left = true;
    assert!(panel.settled());
    panel.open = false;
    assert!(!panel.settled());
}

#[test]
fn an_approved_plan_asks_for_its_models_once() {
    let mut panel = connected();
    panel.notice = Some(Notice::Failed(Failure::Connection));
    assert!(panel.load_models().is_none(), "a failure waits for a retry");
    panel.notice = None;
    assert!(matches!(
        panel.load_models(),
        Some(PanelEvent::ChatGptSettings {
            command: Command::Catalog { account_id }, ..
        }) if account_id == "one"
    ));
    assert!(panel.load_models().is_none(), "one request is on its way");
    let mut listed = connected();
    listed.catalog = models();
    assert!(listed.load_models().is_none());
    let mut unapproved = connected();
    unapproved.profile = Some(Profile {
        permission: true,
        approved: false,
    });
    assert!(unapproved.load_models().is_none());
}

#[test]
fn a_model_shows_its_exact_name_only_when_that_tells_more() {
    use controls::exact_name;
    assert_eq!(exact_name("GPT-6.1 mini", "gpt-6.1-mini"), None);
    assert_eq!(
        exact_name("Thinking", "gpt-6.1-thinking").as_deref(),
        Some("gpt-6.1-thinking")
    );
    assert_eq!(exact_name("GPT-61", "gpt-6.1").as_deref(), Some("gpt-6.1"));
}

#[test]
fn a_lost_model_is_replaced_without_another_sign_in() {
    let verify = Action::ForAccount("one".into(), AccountAction::Verify("saved".into()));
    for (failure, lost) in [
        (WireFailure::ModelUnavailable, true),
        (WireFailure::AccessDenied, true),
        (WireFailure::SessionExpired, false),
    ] {
        let mut panel = connected();
        panel.catalog = models();
        panel.model = Some("saved".into());
        let Some(PanelEvent::ChatGptSettings { request_id, .. }) = panel.action(verify.clone())
        else {
            panic!("expected a verification request")
        };
        let scrolled = gpui::point(gpui::px(0.), gpui::px(-80.));
        panel.list.set_offset(scrolled);
        panel.received(request_id, Event::Failed { message: failure }, true);
        assert!(panel.rejected());
        assert_eq!(panel.model_lost(), lost);
        // The reason stands at the top of the list.
        assert_eq!(panel.list.offset(), gpui::Point::default());
    }
}

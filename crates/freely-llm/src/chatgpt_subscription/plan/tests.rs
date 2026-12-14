use super::*;
use crate::jobs::RequestJobs;
use tokio::sync::oneshot;

#[test]
fn remount_retains_the_transport_and_requires_the_same_registration_and_model() {
    let host = uuid::Uuid::new_v4();
    let registration =
        ChatGptRegistration::restore(host, "fixture-client", "fixture-subject").unwrap();
    let grant = |model: &str| {
        let approval = Arc::new(PlanApproval::new(
            "fixture-token".into(),
            Instant::now() + Duration::from_secs(30),
        ));
        approval
            .record_models(&[ChatGptModel {
                slug: model.into(),
                display_name: model.into(),
            }])
            .unwrap();
        approval
    };
    let original = ChatGptPlanProvider::new(
        registration.clone(),
        grant("exact-model"),
        "exact-model",
        "http://127.0.0.1:9/v1/responses",
        Arc::default(),
    )
    .unwrap();
    let renewed = original
        .remount_approval(&registration, grant("exact-model"))
        .unwrap();
    assert!(Arc::ptr_eq(&original.transport, &renewed.transport));
    assert!(!Arc::ptr_eq(&original.approval, &renewed.approval));
    assert!(matches!(
        original.remount_approval(&registration, grant("other-model")),
        Err(ChatGptPlanError::ModelUnavailable)
    ));
    let other = ChatGptRegistration::restore(host, "other-client", "fixture-subject").unwrap();
    assert!(matches!(
        original.remount_approval(&other, grant("exact-model")),
        Err(ChatGptPlanError::Account(ChatGptAuthError::InvalidIdentity))
    ));
}

#[test]
fn plan_withdrawal_stops_pending_upload_even_if_the_relay_is_still_active() {
    let approval = Arc::new(PlanApproval::new(
        "fixture-token".into(),
        Instant::now() + Duration::from_secs(60),
    ));
    let check_upload = |upload| {
        PlanOutput {
            approval: approval.clone(),
            upload,
        }
        .upload_admission()
        .unwrap()
    };
    let relayed = check_upload(Some(Arc::new(|| true)));
    assert!(relayed());
    assert!(!check_upload(Some(Arc::new(|| false)))());
    let direct = check_upload(None);
    assert!(direct());
    approval.withdraw();
    assert!(!relayed());
    assert!(!direct());
}

#[tokio::test]
async fn withdrawal_fences_prepared_events_and_errors_before_enqueue() {
    tokio::time::timeout(Duration::from_secs(5), async {
        for prepared in [
            Ok(LlmEvent::TextDelta("decoded before withdrawal".into())),
            Ok(LlmEvent::Completed),
            Err(LlmError::ChatGptPlan(ChatGptPlanError::Network)),
        ] {
            let approval = Arc::new(PlanApproval::new(
                "fixture-token".into(),
                Instant::now() + Duration::from_secs(60),
            ));
            let gate = PlanOutput {
                approval: approval.clone(),
                upload: None,
            };
            let failure_gate = gate.clone();
            let jobs = RequestJobs::default();
            let (ready, prepared_to_publish) = oneshot::channel();
            let (resume, may_publish) = oneshot::channel();
            let mut stream = jobs
                .spawn_with_failure(
                    jobs.admission_epoch().unwrap(),
                    move |output| async move {
                        ready.send(()).unwrap();
                        may_publish.await.unwrap();
                        gate.emit(&output, prepared?)
                    },
                    move |output, error| failure_gate.report_failure(output, error),
                )
                .unwrap();

            prepared_to_publish.await.unwrap();
            approval.withdraw();
            resume.send(()).unwrap();

            assert_eq!(stream.recv().await, Some(Err(LlmError::Cancelled)));
            assert_eq!(stream.recv().await, None);
        }
    })
    .await
    .unwrap();
}

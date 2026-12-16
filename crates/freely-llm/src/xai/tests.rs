use super::{XaiCatalogError, XaiResponsesProvider};
use crate::http::fixture::{accept_json, respond as send};
use crate::{InMemoryCredentialStore, SharedRequestBudget, XaiConfiguration, XaiError};
use serde_json::json;
use std::{future::Future, sync::Arc, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
};
use url::Url;

const KEY: &str = "synthetic-key";
const NFC: &str = "Grok-Café-V1";
const NFD: &str = "Grok-Cafe\u{301}-V1";

async fn within(test: impl Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(5), test)
        .await
        .expect("xAI catalog loopback fixture timed out");
}

async fn setup(api_key: Option<&str>) -> (TcpListener, Url, XaiResponsesProvider) {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = Url::parse(&format!(
        "http://{}/v1/language-models",
        server.local_addr().unwrap()
    ))
    .unwrap();
    let provider = XaiResponsesProvider::new(
        Arc::new(InMemoryCredentialStore::new(api_key.map(str::to_owned))),
        XaiConfiguration::default(),
        Arc::new(SharedRequestBudget::default()),
    );
    (server, origin, provider)
}

async fn accept(server: &TcpListener) -> TcpStream {
    let (stream, _) = accept_json(
        server,
        "GET /v1/language-models HTTP/1.1",
        Some("Bearer synthetic-key"),
    )
    .await;
    stream
}

async fn respond(mut stream: TcpStream, status: u16, headers: &str, body: &str) {
    send(&mut stream, status, headers, body, body.len()).await;
}

#[tokio::test]
async fn xai_catalog_reports_an_authentication_failure_for_a_rejected_key() {
    let (listener, endpoint, adapter) = setup(Some(KEY)).await;
    crate::http::fixture::assert_catalog_denial(
        &listener,
        "/v1/language-models",
        adapter.models_at(endpoint),
    )
    .await;
}

#[tokio::test]
async fn catalog_preserves_text_model_ids_and_wire_order_without_flattening_aliases() {
    within(async {
        let (server, endpoint, provider) = setup(Some(KEY)).await;
        let fixture = async {
            let models = json!({
                "models": [
                    {
                        "id": NFD,
                        "aliases": ["grok-latest"],
                        "input_modalities": ["text"],
                        "output_modalities": ["text", "future-modality"],
                    },
                    {
                        "id": "grok-image-output",
                        "input_modalities": ["text"],
                        "output_modalities": ["image"],
                    },
                    {
                        "id": NFC,
                        "input_modalities": ["text", "image"],
                        "output_modalities": ["text"],
                    },
                ],
            });
            respond(
                accept(&server).await,
                200,
                "Content-Type: application/json\r\n",
                &models.to_string(),
            )
            .await;
        };
        let ((), result) = tokio::join!(fixture, provider.models_at(endpoint));
        let ids = result.unwrap();
        assert_eq!(
            ids.iter().map(|id| id.as_bytes()).collect::<Vec<_>>(),
            [NFD.as_bytes(), NFC.as_bytes()],
        );
    })
    .await;
}

#[tokio::test]
async fn oversized_catalog_is_rejected_from_headers_even_if_the_body_never_arrives() {
    within(async {
        let (server, endpoint, provider) = setup(Some(KEY)).await;
        let fixture = async {
            let mut socket = accept(&server).await;
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1048577\r\n\r\n").await.unwrap();
            // A client must not wait for this body or classify it as a network error.
            socket.shutdown().await.unwrap();
        };
        let ((), result) = tokio::join!(fixture, provider.models_at(endpoint));
        assert_eq!(result, Err(XaiCatalogError::MalformedCatalog));
    }).await;
}

#[tokio::test]
async fn catalog_rejects_blank_ids_that_cannot_be_saved() {
    within(async {
        let (server, endpoint, provider) = setup(Some(KEY)).await;
        let fixture = async {
            let models = json!({"models": [{"id":"   ", "output_modalities":["text"]}]});
            respond(
                accept(&server).await,
                200,
                "Content-Type: application/json\r\n",
                &models.to_string(),
            )
            .await;
        };
        let ((), result) = tokio::join!(fixture, provider.models_at(endpoint));
        assert_eq!(result, Err(XaiCatalogError::MalformedCatalog));
    })
    .await;
}

#[tokio::test]
async fn catalog_rejects_exact_duplicate_ids() {
    within(async {
        let (server, endpoint, provider) = setup(Some(KEY)).await;
        let fixture = async {
            let duplicate = json!({"id": NFC, "output_modalities": ["text"]});
            let models = json!({"models": [duplicate.clone(), duplicate]});
            respond(
                accept(&server).await,
                200,
                "Content-Type: application/json\r\n",
                &models.to_string(),
            )
            .await;
        };
        let ((), result) = tokio::join!(fixture, provider.models_at(endpoint));
        assert!(matches!(result, Err(XaiCatalogError::MalformedCatalog)));
    })
    .await;
}

#[tokio::test]
async fn catalog_leaves_redirects_and_server_failures_to_the_caller() {
    within(async {
        let (server, endpoint, provider) = setup(Some(KEY)).await;
        let redirected = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let location = format!(
            "Location: http://{}/other\r\n",
            redirected.local_addr().unwrap(),
        );
        let fixture = async {
            respond(accept(&server).await, 307, &location, "").await;
            respond(accept(&server).await, 503, "", "").await;
        };
        let requests = async {
            assert!(matches!(
                provider.models_at(endpoint.clone()).await,
                Err(XaiCatalogError::Provider(XaiError::Rejected {
                    status: 307
                }))
            ));
            assert!(matches!(
                provider.models_at(endpoint).await,
                Err(XaiCatalogError::Provider(XaiError::Server { status: 503 }))
            ));
        };
        tokio::select! {
            ((), ()) = async { tokio::join!(fixture, requests) } => {}
            result = redirected.accept() => panic!("xAI catalog followed a redirect: {result:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn catalog_missing_key_does_not_contact_the_service() {
    within(async {
        let (server, endpoint, provider) = setup(None).await;
        tokio::select! {
            result = provider.models_at(endpoint) => {
                assert!(matches!(result, Err(XaiCatalogError::Provider(XaiError::MissingCredential))));
            }
            result = server.accept() => panic!("xAI catalog dialled without its API key: {result:?}"),
        }
    })
    .await;
}

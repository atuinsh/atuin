use std::num::NonZeroU64;

use atuin_domain::caps::{CapServer, CapabilitiesCap, PageSizeCap};
use rstest::rstest;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{build_session, memory_store, mock_client, server};
use crate::record::sync::DEFAULT_PAGE_SIZE;

async fn mount_caps(server: &MockServer, advertised: Option<u64>) {
    let mut caps = CapServer::new().add(CapabilitiesCap { version: 1 }).unwrap();
    if let Some(page_size) = advertised {
        caps = caps
            .add(PageSizeCap {
                version: 1,
                page_size,
            })
            .unwrap();
    }
    Mock::given(method("GET"))
        .and(path("/api/v0/capabilities"))
        .respond_with(ResponseTemplate::new(200).set_body_string(caps.body().to_owned()))
        .mount(server)
        .await;
}

#[rstest]
#[case::advertised(Some(250), NonZeroU64::new(250).unwrap())]
#[case::absent(None, DEFAULT_PAGE_SIZE)]
#[case::zero_falls_back(Some(0), DEFAULT_PAGE_SIZE)]
#[tokio::test]
async fn get_page_size_negotiates_from_capabilities(
    #[future] server: MockServer,
    #[case] advertised: Option<u64>,
    #[case] expected: NonZeroU64,
) {
    let server = server.await;
    mount_caps(&server, advertised).await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), memory_store().await).await;

    assert_eq!(session.get_page_size().await, expected);
}

#[rstest]
#[tokio::test]
async fn with_page_size_overrides_negotiation(#[future] server: MockServer) {
    let server = server.await;
    mount_caps(&server, Some(250)).await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), memory_store().await)
        .await
        .with_page_size(NonZeroU64::new(7).unwrap());

    assert_eq!(session.get_page_size().await, NonZeroU64::new(7).unwrap());
}

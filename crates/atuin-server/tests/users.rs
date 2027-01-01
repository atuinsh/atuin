use std::time::Duration;

use atuin_client::api_client;
use atuin_client::auth::{AuthClient as _, AuthResponse, LegacyAuthClient};
use atuin_common::utils::uuid_v7;
use atuin_domain::api::{LoginRequest, RegisterRequest};
use reqwest::StatusCode;
use reqwest::header::RETRY_AFTER;
use rstest::{fixture, rstest};
use secrecy::SecretString;

mod common;

type TestServer = (url::Url, tokio::sync::oneshot::Sender<()>, tokio::task::JoinHandle<()>);

#[fixture]
async fn server() -> TestServer {
    let path = format!("/{}", uuid_v7().as_simple());
    common::start_server(&path).await
}

/// Deleting an account takes its password as well as a session token, so a leaked token alone
/// cannot delete the account.
#[rstest]
#[case::right_password("correct horse", true)]
#[case::wrong_password("wrong horse", false)]
#[tokio::test]
async fn deleting_an_account_needs_its_password(
    #[future] server: TestServer,
    #[case] given: &str,
    #[case] deleted: bool,
) {
    let (address, shutdown, server_task) = server.await;

    let username = uuid_v7().as_simple().to_string();
    let password = SecretString::from("correct horse");
    let anonymous = LegacyAuthClient::new(
        &address,
        None,
        Duration::from_secs(5),
        Duration::from_secs(30),
        Default::default(),
    );
    let AuthResponse::Success { session, .. } =
        anonymous.register(&username, &format!("{username}@example.com"), &password).await.unwrap()
    else {
        unreachable!("the sync server has no two-factor auth");
    };
    let client = LegacyAuthClient::new(
        &address,
        Some(session),
        Duration::from_secs(5),
        Duration::from_secs(30),
        Default::default(),
    );

    let result = client.delete_account(&given.into(), None).await;
    assert_eq!(result.is_ok(), deleted);

    let logs_in = anonymous.login(&username, &password, None).await.is_ok();
    assert_eq!(logs_in, !deleted);

    shutdown.send(()).unwrap();
    server_task.await.unwrap();
}

/// An operator can create a user who can then log in, reset their forgotten password without
/// logging their machines out, and delete them so they can no longer log in.
#[rstest]
#[tokio::test]
async fn operator_creates_resets_and_deletes_a_user(#[future] server: TestServer) {
    let (address, shutdown, server_task) = server.await;

    let username = uuid_v7().as_simple().to_string();
    let email = format!("{username}@example.com");
    let password = uuid_v7().as_simple().to_string();
    common::run_server_command(
        &["admin", "user", "create", "--email", &email, &username],
        &format!("{password}\n"),
    )
    .await;
    let logged_in = common::login(&address, username.clone(), password).await;

    let new_password = uuid_v7().as_simple().to_string();
    common::run_server_command(
        &["admin", "user", "set-password", &username],
        &format!("{new_password}\n"),
    )
    .await;

    let client = common::login(&address, username.clone(), new_password.clone()).await;
    assert_eq!(client.me().await.unwrap().username, username);
    assert_eq!(logged_in.me().await.unwrap().username, username);

    common::run_server_command(&["admin", "user", "delete", "--yes", &username], "").await;

    let login = LoginRequest {
        username,
        password: new_password.into(),
        totp_code: None,
    };
    assert!(api_client::login(&address, login, &Default::default()).await.is_err());

    shutdown.send(()).unwrap();
    server_task.await.unwrap();
}

#[rstest]
#[tokio::test]
async fn multi_user_test(#[future] server: TestServer) {
    let (address, shutdown, server_task) = server.await;

    // -- REGISTRATION --

    let user_one = uuid_v7().as_simple().to_string();
    let password_one = uuid_v7().as_simple().to_string();
    let client_one = common::register_inner(&address, &user_one, &password_one).await;

    // the session token works
    let status = client_one.me().await.unwrap();
    assert_eq!(status.username, user_one);

    let user_two = uuid_v7().as_simple().to_string();
    let password_two = uuid_v7().as_simple().to_string();
    let client_two = common::register_inner(&address, &user_two, &password_two).await;

    // the session token works
    let status = client_two.me().await.unwrap();
    assert_eq!(status.username, user_two);

    // check that we can change user one's password, and _this does not affect user two_

    let current_password = password_one;
    let new_password = uuid_v7().as_simple().to_string();
    let result =
        client_one.change_password(&current_password.into(), &new_password.clone().into()).await;

    // the password change request succeeded
    assert!(result.is_ok());

    // -- LOGIN --

    let client_one = common::login(&address, user_one.clone(), new_password).await;
    let client_two = common::login(&address, user_two.clone(), password_two).await;

    // login with new password yields a working token
    let status = client_one.me().await.unwrap();
    assert_eq!(status.username, user_one);
    assert_ne!(status.username, user_two);

    let status = client_two.me().await.unwrap();
    assert_eq!(status.username, user_two);

    shutdown.send(()).unwrap();
    server_task.await.unwrap();
}

#[rstest]
#[tokio::test]
async fn login_attempts_are_throttled(#[future] server: TestServer) {
    let (address, shutdown, server_task) = server.await;
    let username = uuid_v7().as_simple().to_string();
    common::register_inner(&address, &username, "correct horse").await;
    let client = reqwest::Client::new();

    let mut statuses = Vec::new();
    for _ in 0..20 {
        let response = client
            .post(format!("{address}/login"))
            .json(&LoginRequest {
                username: username.clone(),
                password: "wrong horse".into(),
                totp_code: None,
            })
            .send()
            .await
            .unwrap();
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            assert!(response.headers().contains_key(RETRY_AFTER));
        }
        statuses.push(response.status());
    }

    assert!(statuses.contains(&StatusCode::UNAUTHORIZED));
    assert!(statuses.contains(&StatusCode::TOO_MANY_REQUESTS));

    shutdown.send(()).unwrap();
    server_task.await.unwrap();
}

#[rstest]
#[tokio::test]
async fn duplicate_registrations_are_throttled(#[future] server: TestServer) {
    let (address, shutdown, server_task) = server.await;
    let username = uuid_v7().as_simple().to_string();
    common::register_inner(&address, &username, "correct horse").await;
    let client = reqwest::Client::new();

    let mut statuses = Vec::new();
    for _ in 0..20 {
        let response = client
            .post(format!("{address}/register"))
            .json(&RegisterRequest {
                username: username.clone(),
                email: format!("{username}@example.com"),
                password: "another password".into(),
            })
            .send()
            .await
            .unwrap();
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            assert!(response.headers().contains_key(RETRY_AFTER));
        }
        statuses.push(response.status());
    }

    assert!(statuses.contains(&StatusCode::BAD_REQUEST));
    assert!(statuses.contains(&StatusCode::TOO_MANY_REQUESTS));

    shutdown.send(()).unwrap();
    server_task.await.unwrap();
}

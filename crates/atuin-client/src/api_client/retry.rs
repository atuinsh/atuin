//! Retries for sync requests that fail transiently.
//!
//! A request goes out again only when a repeat cannot change what the server ends up storing:
//!
//! - A connection that never opened means the server never saw the request, so any request is
//!   resent.
//! - A connection that broke mid-exchange, or a transient status (`500`, `502`, `503`), may come
//!   after the server acted, so only a [`Replay::Safe`] request is resent: an idempotent method, or
//!   a `POST` to an endpoint that ignores duplicates, which says so by carrying [`Replay::Safe`] as
//!   a request extension.
//!
//! A timed-out attempt is never resent, whether the client gave up (`network_timeout`,
//! `network_connect_timeout`) or a proxy did (`408`, `504`): it already waited out a whole timeout,
//! and repeating it would multiply the wait. Nor is an answer carrying `Retry-After`: the server
//! asked to be left alone for a while, and a quick resend would ignore that.
//!
//! The middleware sees an exchange only up to the response head. A connection that breaks while
//! the caller reads the response body reaches the caller unretried.

use std::num::NonZeroU32;
use std::time::Duration;

use async_trait::async_trait;
use atuin_common::futures::Backoff;
use http::Extensions;
use reqwest::header::RETRY_AFTER;
use reqwest::{Request, Response, StatusCode};
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware, Middleware, Next};

/// Whether the server tolerates receiving a request more than once.
///
/// Follows the request's method unless the request carries one as an
/// [extension](reqwest_middleware::RequestBuilder::with_extension).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replay {
    /// A repeat leaves the server as a single delivery would.
    Safe,
    /// A repeat may apply the request twice.
    Unsafe,
}

impl Replay {
    fn of(req: &Request, ext: &Extensions) -> Self {
        match ext.get::<Self>() {
            Some(replay) => *replay,
            None if req.method().is_idempotent() => Self::Safe,
            None => Self::Unsafe,
        }
    }
}

/// How an attempt failed, for deciding whether to send the request again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    /// The connection never opened, so the server never saw the request.
    Unsent,
    /// The exchange broke off or the server answered with a transient status, possibly after
    /// acting on the request.
    MaybeApplied,
}

impl Failure {
    /// Classify an attempt, or `None` when it succeeded or would fail the same way again.
    fn of(result: &reqwest_middleware::Result<Response>) -> Option<Self> {
        match result {
            Ok(resp) => Self::of_response(resp),
            Err(reqwest_middleware::Error::Reqwest(err)) => Self::of_error(err),
            Err(reqwest_middleware::Error::Middleware(_)) => None,
        }
    }

    fn of_response(resp: &Response) -> Option<Self> {
        if resp.headers().contains_key(RETRY_AFTER) {
            return None;
        }
        match resp.status() {
            // S3 asks for a `500` to be retried, and the sync server answers one when a database
            // write fails.
            StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE => Some(Self::MaybeApplied),
            _ => None,
        }
    }

    fn of_error(err: &reqwest::Error) -> Option<Self> {
        // Checked first: a connect timeout is also a connect error.
        if err.is_timeout() {
            return None;
        }
        if err.is_connect() {
            return Some(Self::Unsent);
        }
        err.is_request().then_some(Self::MaybeApplied)
    }

    /// Whether a request that failed this way may be sent again.
    const fn allows_resend(self, replay: Replay) -> bool {
        match (self, replay) {
            (Self::Unsent, Replay::Safe | Replay::Unsafe) | (Self::MaybeApplied, Replay::Safe) => {
                true
            }
            (Self::MaybeApplied, Replay::Unsafe) => false,
        }
    }
}

/// Reqwest middleware that sends a request again after a transient failure, as the
/// [module docs](self) lay out.
#[derive(Debug, Clone, Copy)]
pub struct RetryMiddleware {
    /// The waits between attempts.
    backoff: Backoff,
    /// The most times one request is sent, the first included.
    attempts: NonZeroU32,
}

impl RetryMiddleware {
    /// The policy every sync request goes through.
    ///
    /// Four attempts, about 0.5s, 1s and 2s apart: enough to ride out a dropped connection or a
    /// proxy blip, with under 4s of waiting before a foreground `atuin sync` reports a failure.
    pub const SYNC: Self = Self {
        backoff: Backoff::Exponential {
            initial: Duration::from_millis(500),
            max: Duration::from_secs(2),
            factor: NonZeroU32::new(2).unwrap(),
        },
        attempts: NonZeroU32::new(4).unwrap(),
    };

    /// Wrap `client` so its requests retry under this policy.
    pub fn wrap(self, client: reqwest::Client) -> ClientWithMiddleware {
        ClientBuilder::new(client).with(self).build()
    }
}

#[async_trait]
impl Middleware for RetryMiddleware {
    async fn handle(
        &self,
        req: Request,
        ext: &mut Extensions,
        next: Next<'_>,
    ) -> reqwest_middleware::Result<Response> {
        let replay = Replay::of(&req, ext);
        let mut delays = self.backoff.delays();

        for attempt in 1..self.attempts.get() {
            // A streaming body cannot be sent twice, so it gets only the final attempt below.
            let Some(copy) = req.try_clone() else {
                break;
            };

            let result = next.clone().run(copy, ext).await;
            let Some(failure) = Failure::of(&result).filter(|f| f.allows_resend(replay)) else {
                return result;
            };

            let delay = delays.next_delay();
            debug!(
                attempt,
                ?failure,
                status = ?result.as_ref().ok().map(Response::status),
                method = %req.method(),
                path = req.url().path(),
                ?delay,
                "resending a sync request after a transient failure"
            );
            tokio::time::sleep(delay).await;
        }

        next.run(req, ext).await
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use reqwest::Method;
    use reqwest::dns::{Addrs, Name, Resolve, Resolving};
    use rstest::{fixture, rstest};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    use super::*;

    /// The most times the test client sends a request.
    const ATTEMPTS: NonZeroU32 = NonZeroU32::new(3).unwrap();

    /// How [`FlakyServer`] fails a connection.
    #[derive(Debug, Clone, Copy)]
    enum Flake {
        /// Answer with this status.
        Answer(u16),
        /// Answer with this status and a `Retry-After`.
        Defer(u16),
        /// Read the request, then close the connection without answering.
        Hangup,
        /// Read the request, then hold the connection open without answering.
        Stall,
    }

    /// A loopback HTTP server that fails its first connections, then answers `200` to the rest.
    struct FlakyServer {
        addr: SocketAddr,
        connections: Arc<AtomicUsize>,
        task: JoinHandle<()>,
    }

    impl FlakyServer {
        /// Fail the first `flakes` connections with `flake`.
        async fn start(flake: Flake, flakes: usize) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let connections = Arc::new(AtomicUsize::new(0));
            let seen = connections.clone();

            let task = tokio::spawn(async move {
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let n = seen.fetch_add(1, Ordering::SeqCst);
                    let mut buf = [0u8; 4096];
                    let _ = socket.read(&mut buf).await;

                    let (status, headers) = match flake {
                        _ if n >= flakes => (200, ""),
                        Flake::Answer(status) => (status, ""),
                        Flake::Defer(status) => (status, "Retry-After: 60\r\n"),
                        Flake::Hangup => continue,
                        Flake::Stall => {
                            // Returns once the client gives up and closes the connection.
                            let _ = socket.read(&mut buf).await;
                            continue;
                        }
                    };
                    let response = format!(
                        "HTTP/1.1 {status} Flaky\r\n{headers}Content-Length: 0\r\nConnection: \
                         close\r\n\r\n"
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                }
            });

            Self {
                addr,
                connections,
                task,
            }
        }

        /// A server that answers every connection `200`.
        async fn healthy() -> Self {
            Self::start(Flake::Hangup, 0).await
        }

        fn url(&self) -> String {
            format!("http://{}/", self.addr)
        }

        fn connections(&self) -> usize {
            self.connections.load(Ordering::SeqCst)
        }
    }

    impl Drop for FlakyServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    /// Fails its first lookup, then resolves every name to one address.
    struct FlakyResolver {
        addr: SocketAddr,
        failed: AtomicBool,
    }

    impl Resolve for FlakyResolver {
        fn resolve(&self, _: Name) -> Resolving {
            let addr = self.addr;
            let failed_before = self.failed.swap(true, Ordering::SeqCst);
            Box::pin(async move {
                if !failed_before {
                    return Err("lookup failed".into());
                }
                Ok(Box::new(std::iter::once(addr)) as Addrs)
            })
        }
    }

    impl RetryMiddleware {
        /// Sends at most [`ATTEMPTS`] times, with no wait between attempts.
        const INSTANT: Self = Self {
            backoff: Backoff::Constant(Duration::ZERO),
            attempts: ATTEMPTS,
        };
    }

    #[fixture]
    fn client() -> ClientWithMiddleware {
        RetryMiddleware::INSTANT.wrap(reqwest::Client::new())
    }

    #[rstest]
    #[case::internal_server_error(Flake::Answer(500), 200)]
    #[case::bad_gateway(Flake::Answer(502), 200)]
    #[case::service_unavailable(Flake::Answer(503), 200)]
    #[case::service_unavailable_with_retry_after(Flake::Defer(503), 503)]
    #[case::request_timeout(Flake::Answer(408), 408)]
    #[case::gateway_timeout(Flake::Answer(504), 504)]
    #[case::bad_request(Flake::Answer(400), 400)]
    #[case::unauthorized(Flake::Answer(401), 401)]
    #[case::conflict(Flake::Answer(409), 409)]
    #[case::precondition_failed(Flake::Answer(412), 412)]
    #[case::too_many_requests(Flake::Answer(429), 429)]
    #[tokio::test]
    async fn resends_only_after_a_transient_status(
        client: ClientWithMiddleware,
        #[case] flake: Flake,
        #[case] answered: u16,
    ) {
        let server = FlakyServer::start(flake, 1).await;

        let resp = client.get(server.url()).send().await.unwrap();

        assert_eq!(resp.status().as_u16(), answered);
    }

    /// A request that may have reached the server is sent again only if the server tolerates the
    /// repeat. Resending a non-idempotent request would apply it twice.
    #[rstest]
    #[case::get(Method::GET, None, 2)]
    #[case::put(Method::PUT, None, 2)]
    #[case::delete(Method::DELETE, None, 2)]
    #[case::post(Method::POST, None, 1)]
    #[case::patch(Method::PATCH, None, 1)]
    #[case::post_declared_safe(Method::POST, Some(Replay::Safe), 2)]
    #[case::get_declared_unsafe(Method::GET, Some(Replay::Unsafe), 1)]
    #[tokio::test]
    async fn resends_only_what_the_server_tolerates_twice(
        client: ClientWithMiddleware,
        #[values(Flake::Answer(503), Flake::Hangup)] flake: Flake,
        #[case] method: Method,
        #[case] replay: Option<Replay>,
        #[case] sent: usize,
    ) {
        let server = FlakyServer::start(flake, 1).await;

        let mut req = client.request(method, server.url()).body("payload");
        if let Some(replay) = replay {
            req = req.with_extension(replay);
        }
        let _ = req.send().await;

        assert_eq!(server.connections(), sent);
    }

    /// A failed lookup means the request never left this machine, so even a request the server
    /// must not see twice is resent.
    #[rstest]
    #[tokio::test]
    async fn resends_any_request_the_server_never_saw(
        #[values(Method::GET, Method::POST, Method::PATCH)] method: Method,
    ) {
        let server = FlakyServer::healthy().await;
        let resolver = FlakyResolver {
            addr: server.addr,
            failed: AtomicBool::new(false),
        };
        let client = RetryMiddleware::INSTANT
            .wrap(reqwest::Client::builder().dns_resolver(resolver).build().unwrap());

        let url = format!("http://sync.invalid:{}/", server.addr.port());
        let resp = client.request(method, url).send().await.unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(server.connections(), 1);
    }

    /// A timed-out attempt already waited out the whole timeout; resending it would multiply the
    /// wait.
    #[rstest]
    #[tokio::test]
    async fn does_not_resend_a_timed_out_request() {
        let server = FlakyServer::start(Flake::Stall, 1).await;
        let client = RetryMiddleware::INSTANT
            .wrap(reqwest::Client::builder().timeout(Duration::from_millis(100)).build().unwrap());

        let err = client.get(server.url()).send().await.unwrap_err();

        assert!(err.is_timeout(), "{err:?}");
        assert_eq!(server.connections(), 1);
    }

    #[rstest]
    #[tokio::test]
    async fn gives_up_after_its_attempts_with_the_last_answer(client: ClientWithMiddleware) {
        let server = FlakyServer::start(Flake::Answer(503), usize::MAX).await;

        let resp = client.get(server.url()).send().await.unwrap();

        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(server.connections(), usize::try_from(ATTEMPTS.get()).unwrap());
    }

    /// A streaming body cannot be replayed, so it is sent once rather than panicking.
    #[rstest]
    #[tokio::test]
    async fn sends_a_streaming_body_once(client: ClientWithMiddleware) {
        let server = FlakyServer::start(Flake::Answer(503), 1).await;
        let chunks = futures::stream::iter([Ok::<_, std::io::Error>("payload")]);

        let resp =
            client.put(server.url()).body(reqwest::Body::wrap_stream(chunks)).send().await.unwrap();

        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(server.connections(), 1);
    }
}

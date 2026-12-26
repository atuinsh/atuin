use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use async_stream::try_stream;
use atuin_common::range::{Chunks, RangeExt};
use atuin_common::url::UrlAppendExt;
use atuin_common::userio;
use atuin_domain::api::{
    ATUIN_CARGO_VERSION, ATUIN_HEADER_VERSION, ATUIN_VERSION, ChangePasswordRequest, ErrorResponse,
    LoginRequest, LoginResponse, MeResponse, PackfileDownloadResponse, PackfileResponse,
    RegisterRequest, RegisterResponse,
};
use atuin_domain::caps::{AuthHeaderProvider, CapClient, CapMiddleware, CapMismatch};
use atuin_domain::record::{
    EncryptedData, Record, RecordId, RecordIdx, RecordSeriesKey, RecordStatus,
};
use easy_cast::Conv;
use eyre::{Result, bail};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use reqwest::header::{
    AUTHORIZATION, HeaderMap, HeaderName, HeaderValue, InvalidHeaderValue, USER_AGENT,
};
use reqwest::{Response, StatusCode, Url};
use reqwest_middleware::ClientWithMiddleware;
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use semver::Version;
use tracing::{Instrument, instrument};

use crate::packfile::PackedPackfile;
use crate::settings::Settings;

mod retry;
use retry::{Replay, RetryMiddleware};

static APP_USER_AGENT: &str = concat!("atuin/", env!("CARGO_PKG_VERSION"),);

/// How many record pages to download in parallel. See [`Client::records`].
const MAX_RECORDS_CONCURRENT_DOWNLOAD: usize = 8;

/// How many packfile blobs [`Client::upload_packfiles`] transfers concurrently.
const MAX_CONCURRENT_PACKFILE_UPLOADS: usize = 16;

/// Authentication token for sync API requests.
///
/// The sync API supports two authentication methods:
/// - `Bearer`: Hub API tokens (for users authenticated via Atuin Hub)
/// - `Token`: Legacy CLI session tokens (for users registered via CLI or self-hosted)
///
/// When both are available, Hub tokens are preferred as they provide unified
/// authentication across CLI and Hub features.
#[derive(Debug, Clone)]
pub enum AuthToken {
    /// Hub API token, used with "Bearer {token}" header
    Bearer(SecretString),
    /// Legacy CLI session token, used with "Token {token}" header
    Token(SecretString),
}

impl AuthToken {
    /// Format the token as a sensitive Authorization header value.
    pub(crate) fn to_header_value(&self) -> Result<HeaderValue, InvalidHeaderValue> {
        let (scheme, token) = match self {
            Self::Bearer(token) => ("Bearer", token),
            Self::Token(token) => ("Token", token),
        };
        let value = Zeroizing::new(format!("{scheme} {}", token.expose_secret()));
        let mut header = HeaderValue::from_str(&value)?;
        header.set_sensitive(true);
        Ok(header)
    }
}

#[derive(Clone)]
pub struct Client {
    sync_addr: Arc<Url>,
    client: ClientWithMiddleware,
    /// Used for uploading "LFS" data to S3. Carries no default headers, unlike [`Self::client`].
    lfs_client: ClientWithMiddleware,
    caps: Arc<CapClient>,
}

/// A [`reqwest::ClientBuilder`] appropriate for the given extra headers.
///
/// reqwest only strips its own well-known sensitive headers (Authorization,
/// Cookie, ...) when following a cross-host redirect; user-configured extra
/// headers would be forwarded as-is. Since those often carry credentials
/// (e.g. Cloudflare Access secrets), refuse cross-origin redirects entirely
/// whenever extra headers are configured.
pub(crate) fn client_builder(
    extra_headers: &HashMap<String, SecretString>,
) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder();

    if extra_headers.is_empty() {
        return builder;
    }

    builder.redirect(reqwest::redirect::Policy::custom(|attempt| {
        let same_origin = attempt.previous().last().is_some_and(|prev| {
            prev.scheme() == attempt.url().scheme()
                && prev.host_str() == attempt.url().host_str()
                && prev.port_or_known_default() == attempt.url().port_or_known_default()
        });

        if !same_origin {
            attempt.error(
                "refusing to follow cross-origin redirect: extra_headers are configured and will \
                 not be sent to a different origin",
            )
        } else if attempt.previous().len() > 10 {
            attempt.error("too many redirects")
        } else {
            attempt.follow()
        }
    }))
}

/// Build a [`HeaderMap`] from user-configured extra headers (the
/// `extra_headers` setting). Headers Atuin sets itself should be inserted
/// after these so that Atuin's values win.
///
/// Every value is marked sensitive, since these often carry credentials.
pub(crate) fn extra_headers_map(
    extra_headers: &HashMap<String, SecretString>,
) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    for (name, value) in extra_headers {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|e| eyre::eyre!("invalid extra_headers name {name:?}: {e}"))?;
        let mut value = HeaderValue::from_str(value.expose_secret())
            .map_err(|e| eyre::eyre!("invalid extra_headers value for {name:?}: {e}"))?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    Ok(headers)
}

#[instrument(level = "trace", skip_all, err)]
pub async fn register(
    address: &Url,
    username: &str,
    email: &str,
    password: &SecretString,
    extra_headers: &HashMap<String, SecretString>,
) -> Result<RegisterResponse> {
    let req = RegisterRequest {
        email: email.to_owned(),
        username: username.to_owned(),
        password: password.clone(),
    };

    let mut headers = extra_headers_map(extra_headers)?;
    headers.insert(USER_AGENT, APP_USER_AGENT.parse()?);
    headers.insert(ATUIN_HEADER_VERSION, ATUIN_CARGO_VERSION.parse()?);

    let client = client_builder(extra_headers).build()?;

    let url = address.append(["user", username])?;
    let resp = client.get(url).headers(headers.clone()).send().await?;

    if resp.status().is_success() {
        bail!("username already in use");
    }

    let url = address.append(["register"])?;
    let resp = client.post(url).headers(headers).json(&req).send().await?;
    let resp = handle_resp_error(resp).await?;

    if !ensure_version(&resp)? {
        bail!("could not register user due to version mismatch");
    }

    let session = resp.json::<RegisterResponse>().await?;
    Ok(session)
}

#[instrument(level = "trace", skip_all, err)]
pub async fn login(
    address: &Url,
    req: LoginRequest,
    extra_headers: &HashMap<String, SecretString>,
) -> Result<LoginResponse> {
    let url = address.append(["login"])?;
    let client = client_builder(extra_headers).build()?;

    let mut headers = extra_headers_map(extra_headers)?;
    headers.insert(USER_AGENT, APP_USER_AGENT.parse()?);

    let resp = client.post(url).headers(headers).json(&req).send().await?;
    let resp = handle_resp_error(resp).await?;

    if !ensure_version(&resp)? {
        bail!("Could not login due to version mismatch");
    }

    let session = resp.json::<LoginResponse>().await?;
    Ok(session)
}

#[cfg(feature = "check-update")]
#[instrument(level = "trace", skip_all, err)]
pub async fn latest_version() -> Result<Version> {
    use atuin_domain::api::IndexResponse;

    let url = crate::settings::DEFAULT_SYNC_URL.clone();
    let client = reqwest::Client::new();

    let resp = client.get(url).header(USER_AGENT, APP_USER_AGENT).send().await?;
    let resp = handle_resp_error(resp).await?;

    let index = resp.json::<IndexResponse>().await?;
    let version = Version::parse(index.version.as_str())?;

    Ok(version)
}

pub fn ensure_version(response: &Response) -> Result<bool> {
    let version = response.headers().get(ATUIN_HEADER_VERSION);

    let version = if let Some(version) = version {
        match version.to_str() {
            Ok(v) => Version::parse(v),
            Err(e) => {
                bail!("failed to parse server version: {:?}", e);
            }
        }
    } else {
        let mut url = response.url().clone();
        url.set_query(None);
        bail!(
            "{url} did not respond like an Atuin sync server: its response has no \
             {ATUIN_HEADER_VERSION} header. Check that `sync_address` points at your sync server; \
             if it does, the server is too old or unhealthy"
        );
    }?;

    // If the client is newer than the server
    if version.major < ATUIN_VERSION.major {
        userio::log::warn!(
            "sync-version-mismatch",
            client = ATUIN_CARGO_VERSION,
            server = version.to_string()
        );

        return Ok(false);
    }

    Ok(true)
}

#[instrument(level = "trace", skip_all, err)]
async fn handle_resp_error(resp: Response) -> Result<Response> {
    let status = resp.status();
    // Presigned packfile URLs carry their signature in the query string.
    let mut url = resp.url().clone();
    url.set_query(None);

    if status == StatusCode::SERVICE_UNAVAILABLE {
        bail!(
            "Service unavailable: check https://status.atuin.sh (or get in touch with your host)"
        );
    }

    if status == StatusCode::TOO_MANY_REQUESTS {
        bail!("Rate limited; please wait before doing that again");
    }

    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();

        if let Ok(error) = serde_json::from_str::<ErrorResponse>(&body) {
            let reason = error.reason;

            if status.is_client_error() {
                bail!("Invalid request to the service at {url}, {status} - {reason}.");
            }

            bail!(
                "There was an error with the atuin sync service at {url}, server error {status}: \
                 {reason}.\nIf the problem persists, contact the host"
            );
        }

        bail!(
            "There was an error with the atuin sync service at {url}, Status {status}.\nResponse \
             body: {body}\nIf the problem persists, contact the host"
        );
    }

    Ok(resp)
}

/// Build the capability reader for a sync server.
#[instrument(level = "trace", skip_all, err)]
pub fn caps_client(settings: &Arc<Settings>) -> Result<Arc<CapClient>> {
    let auth_settings = Arc::clone(settings);

    let auth = AuthHeaderProvider::new(move || {
        let settings = auth_settings.clone();
        Box::pin(async move {
            settings.sync_auth_token().await.ok().and_then(|t| t.to_header_value().ok())
        })
    });

    let http = caps_http(&settings.extra_headers)?
        .connect_timeout(settings.network_connect_timeout)
        .timeout(settings.network_timeout)
        .build()?;

    // Not retried: the daemon's `HistoryJournal::finish` waits for this first fetch, so resending it
    // would hold up every command while the server is unreachable. A failed fetch only leaves the
    // capabilities unknown, falling back to defaults, until a later request refreshes them.
    Ok(CapClient::new_with_auth(
        settings.sync_address.append_path("api/v0/capabilities")?,
        http,
        Some(auth),
    ))
}

/// Delete the user's entire remote record store.
pub async fn delete_remote_store(settings: &Arc<Settings>) -> Result<()> {
    // The store can hold a lot of data, so the delete gets a longer network timeout than usual.
    session_client(settings, settings.network_timeout * 10).await?.delete_store().await
}

/// The username of the account that this machine is logged in to.
pub async fn logged_in_username(settings: &Arc<Settings>) -> Result<String> {
    let me = session_client(settings, settings.network_timeout).await?.me().await?;
    Ok(me.username)
}

/// A client of the sync server with the saved session and a network timeout of `timeout`.
async fn session_client(settings: &Arc<Settings>, timeout: Duration) -> Result<Client> {
    Client::new(
        settings.sync_address.clone(),
        &settings.sync_auth_token().await?,
        settings.network_connect_timeout,
        timeout,
        &settings.extra_headers,
        caps_client(settings)?,
    )
}

/// Build an anonymous capability reader: every fetch sees the server-global
/// document. For contexts with no user auth in play (tests, tooling).
pub fn caps_client_anonymous(
    sync_addr: &Url,
    extra_headers: &HashMap<String, SecretString>,
) -> Result<Arc<CapClient>> {
    Ok(CapClient::new(
        sync_addr.append_path("api/v0/capabilities")?,
        caps_http(extra_headers)?.build()?,
    ))
}

fn caps_http(extra_headers: &HashMap<String, SecretString>) -> Result<reqwest::ClientBuilder> {
    let mut headers = extra_headers_map(extra_headers)?;
    headers.insert(USER_AGENT, APP_USER_AGENT.parse()?);
    headers.insert(ATUIN_HEADER_VERSION, ATUIN_CARGO_VERSION.parse()?);

    Ok(client_builder(extra_headers).default_headers(headers))
}

/// A pending records download for one series, produced by [`Client::records`].
///
/// Owns a cheap [`Client`] clone and the [`RecordSeriesKey`] so the streams it produces are
/// `'static` (spawnable). Choose [`Self::first_from`] to fetch just one record, or [`Self::stream`]
/// to stream the pages a plan covers.
#[must_use]
pub struct RecordsRequest {
    client: Client,
    series: RecordSeriesKey,
}

impl RecordsRequest {
    /// Fetch the series' first record at or after `start`, if it has any.
    pub async fn first_from(self, start: RecordIdx) -> Result<Option<Record<EncryptedData>>> {
        let pages = self.stream((start..start + 1).chunks(1));
        futures::pin_mut!(pages);
        match pages.next().await {
            Some(page) => Ok(page?.into_iter().next()),
            None => Ok(None),
        }
    }

    /// Stream the record pages the `chunks` plan covers for this series.
    ///
    /// The plan lets us prefetch several pages in parallel at predictable offsets; if the server
    /// returns a short page mid-stream we fall back to a serial finish from real progress so no
    /// records are skipped.
    pub fn stream(
        self,
        chunks: Chunks<RecordIdx>,
    ) -> impl Stream<Item = Result<Vec<Record<EncryptedData>>>> + 'static {
        try_stream! {
            // Download the pages in parallel.
            let mut fetches = stream::iter(chunks)
                .map(|p| {
                    let width = p.end - p.start;
                    let fut = self.page(p);
                    async move { fut.await.map(|page| (width, page)) }
                })
                .buffered(MAX_RECORDS_CONCURRENT_DOWNLOAD);

            // Consume the stream and yield the values up.
            let mut progress = 0u64;
            let mut short_page = false;
            while let Some(result) = fetches.next().await {
                let (width, page) = result?;
                if page.is_empty() {
                    return;
                }

                let len = u64::conv(page.len());
                progress += len;
                yield page;

                // The server returned a short page; finish serially from here.
                if len < width {
                    short_page = true;
                    break;
                }
            }
            drop(fetches);

            // Download pages in series.
            //
            // A server could misbehave and return less data than we requested in the "parallel"
            // path.
            //
            // If it does, then we fall back to the serialized path, on the first misbehavior.
            if short_page {
                let recovery = stream::unfold(
                    (chunks.start() + progress, self),
                    move |(cursor, this)| async move {
                        if cursor >= chunks.end() {
                            return None;
                        }
                        let stop = (cursor + chunks.size().get()).min(chunks.end());
                        match this.page(cursor..stop).await {
                            Ok(page) if page.is_empty() => None,
                            Ok(page) => {
                                let next = cursor + u64::conv(page.len());
                                Some((Ok(page), (next, this)))
                            }
                            Err(e) => Some((Err(e), (chunks.end(), this))),
                        }
                    },
                );
                futures::pin_mut!(recovery);
                while let Some(p) = recovery.next().await {
                    yield p?;
                }
            }
        }
    }

    /// Fetch one page of `series`' records: `page.end - page.start` records starting at
    /// `page.start`.
    #[instrument(level = "trace", skip(self), err)]
    async fn page(&self, page: Range<RecordIdx>) -> Result<Vec<Record<EncryptedData>>> {
        let base_url = self.client.sync_addr.append_path("api/v0/record/next")?;
        let width = page.end - page.start;
        let resp = self
            .client
            .client
            .get(base_url)
            .query(&[
                ("host", self.series.host_id.to_string()),
                ("tag", self.series.tag.as_str().to_owned()),
                ("start", page.start.to_string()),
                ("count", width.to_string()),
            ])
            .send()
            .await?;
        let resp = handle_resp_error(resp).await?;
        let records = resp.json::<Vec<Record<EncryptedData>>>().await?;
        Ok(records)
    }
}

/// The standalone server can close an oversized request before its 413 reaches us.
/// Return `None` to split the page. Give an indivisible record to the server to decide.
fn record_upload_body(records: &[Record<EncryptedData>]) -> Result<Option<Vec<u8>>> {
    const LIMIT: usize = 2 * 1024 * 1024;
    // Avoid allocating a large JSON buffer if the ciphertext alone is already too large.
    if records.len() > 1 && records.iter().map(|r| r.data.raw.len()).sum::<usize>() > LIMIT {
        return Ok(None);
    }
    let body = serde_json::to_vec(records)?;
    Ok((records.len() <= 1 || body.len() <= LIMIT).then_some(body))
}

impl Client {
    #[instrument(level = "trace", skip_all, fields(connect_timeout, timeout), err)]
    pub fn new(
        sync_addr: impl Into<Arc<Url>>,
        auth: &AuthToken,
        connect_timeout: Duration,
        timeout: Duration,
        extra_headers: &HashMap<String, SecretString>,
        caps: Arc<CapClient>,
    ) -> Result<Self> {
        let sync_addr: Arc<Url> = sync_addr.into();

        let mut headers = extra_headers_map(extra_headers)?;
        headers.insert(AUTHORIZATION, auth.to_header_value()?);
        headers.insert(USER_AGENT, APP_USER_AGENT.parse()?);

        // used for semver server check
        headers.insert(ATUIN_HEADER_VERSION, ATUIN_CARGO_VERSION.parse()?);

        let client = client_builder(extra_headers)
            .default_headers(headers)
            .connect_timeout(connect_timeout)
            .timeout(timeout)
            .build()?;
        // Retries wrap capability negotiation, so each resend carries the latest known token.
        let client = reqwest_middleware::ClientBuilder::new(client)
            .with(RetryMiddleware::SYNC)
            .with(
                CapMiddleware::builder()
                    .caps(caps.clone())
                    .on_mismatch(CapMismatch::Continue)
                    .build(),
            )
            .build();

        let lfs_client =
            reqwest::Client::builder().connect_timeout(connect_timeout).timeout(timeout).build()?;

        Ok(Self {
            sync_addr,
            client,
            lfs_client: RetryMiddleware::SYNC.wrap(lfs_client),
            caps,
        })
    }

    /// The capability reader this client negotiates against, for capability-gated features to
    /// consult (e.g. `client.caps().get_server::<SomeCap>()`).
    #[must_use]
    pub fn caps(&self) -> &Arc<CapClient> {
        &self.caps
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn me(&self) -> Result<MeResponse> {
        let url = self.sync_addr.append_path("api/v0/me")?;

        let resp = self.client.get(url).send().await?;
        let resp = handle_resp_error(resp).await?;

        if !ensure_version(&resp)? {
            bail!("could not fetch account status due to version mismatch");
        }

        let status = resp.json::<MeResponse>().await?;

        Ok(status)
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn delete_store(&self) -> Result<()> {
        let url = self.sync_addr.append_path("api/v0/store")?;

        let resp = self.client.delete(url).send().await?;

        handle_resp_error(resp).await?;

        Ok(())
    }

    #[instrument(level = "trace", skip_all, fields(count = records.len()), err)]
    pub async fn post_records(&self, records: &[Record<EncryptedData>]) -> Result<()> {
        if let Some(body) = record_upload_body(records)? {
            let url = self.sync_addr.append_path("api/v0/record")?;
            debug!("uploading {} records to {url}", records.len());
            // Servers skip a record whose (host, tag, idx) they already hold.
            let resp = self
                .client
                .post(url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body)
                .with_extension(Replay::Safe)
                .send()
                .await?;
            // A proxy or another server can enforce a smaller limit.
            if resp.status() != StatusCode::PAYLOAD_TOO_LARGE || records.len() <= 1 {
                handle_resp_error(resp).await?;
                return Ok(());
            }
        }
        // Upload the lower indices first so an interruption leaves a contiguous prefix.
        let (first, rest) = records.split_at(records.len() / 2);
        Box::pin(self.post_records(first)).await?;
        Box::pin(self.post_records(rest)).await
    }

    /// Upload a stream of packfile blobs, transferring several concurrently.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn upload_packfiles(
        &self,
        packfiles: impl Stream<Item = Result<PackedPackfile>>,
    ) -> Result<()> {
        let client = self.clone();
        packfiles
            .map(move |packfile| {
                let client = client.clone();
                async move {
                    let PackedPackfile {
                        manifest_id,
                        records,
                        blob,
                    } = packfile?;
                    client.upload_packfile(manifest_id, &records, blob).await
                }
            })
            .buffered(MAX_CONCURRENT_PACKFILE_UPLOADS)
            .try_collect::<()>()
            .await
    }

    /// Upload a single prepared packfile blob.
    #[instrument(level = "trace", skip_all, fields(id = ?manifest_id, count = record_ids.len()), err)]
    async fn upload_packfile(
        &self,
        manifest_id: RecordId,
        record_ids: &[RecordId],
        packfile: impl AsRef<[u8]> + Into<reqwest::Body>,
    ) -> Result<()> {
        let url = self.sync_addr.append_path("api/v0/packfiles")?;
        let body = serde_json::json!({
            "manifest_id": manifest_id,
            "records": record_ids,
            "packfile_size_bytes": packfile.as_ref().len(),
        });
        // The server presigns a fresh upload for a manifest it already holds, so a resend is safe.
        let resp = self.client.post(url).json(&body).with_extension(Replay::Safe).send().await?;
        let resp = handle_resp_error(resp).await?;

        let parsed: PackfileResponse = resp.json().await?;

        // Awesome, we got the packfile response, let's proceed uploading it up now.
        self.put_packfile(parsed.upload_url, packfile).await?;

        self.confirm_packfile(manifest_id).await?;

        Ok(())
    }

    /// Confirm a packfile body upload with the server.
    #[instrument(level = "trace", skip_all, fields(id = ?manifest_id), err)]
    async fn confirm_packfile(&self, manifest_id: RecordId) -> Result<()> {
        let path = format!("api/v0/packfiles/{}/confirm", manifest_id.0);
        let url = self.sync_addr.append(path.split('/').filter(|s| !s.is_empty()))?;
        // Confirming an already-confirmed packfile is a no-op on the server.
        let resp = self.client.post(url).with_extension(Replay::Safe).send().await?;
        handle_resp_error(resp).await?;
        Ok(())
    }

    /// Upload a packfile body to a presigned URL. Unauthenticated by design.
    #[instrument(level = "trace", skip_all, err)]
    async fn put_packfile(
        &self,
        upload_url: Url,
        packfile: impl Into<reqwest::Body>,
    ) -> Result<()> {
        // Not self.client: S3 rejects presigned requests that also carry an Authorization header.
        let resp = self
            .lfs_client
            .put(upload_url)
            .body(packfile)
            .send()
            .await
            .map_err(reqwest_middleware::Error::without_url)?;
        handle_resp_error(resp).await?;
        Ok(())
    }

    #[instrument(level = "trace", skip_all, fields(id = ?manifest_id), err)]
    async fn get_packfile_download_url(&self, manifest_id: RecordId) -> Result<Url> {
        // `append_path` takes `&'static str`; the manifest id is dynamic, so inline its logic.
        let path = format!("api/v0/packfiles/{}", manifest_id.0);
        let url = self.sync_addr.append(path.split('/').filter(|s| !s.is_empty()))?;
        let resp = self.client.get(url).send().await?;
        let resp = handle_resp_error(resp).await?;

        let parsed: PackfileDownloadResponse = resp.json().await?;
        Ok(parsed.download_url)
    }

    /// Download the packfile for the given manifest id.
    #[instrument(level = "trace", skip_all, fields(id = ?manifest_id), err)]
    pub async fn download_packfile(&self, manifest_id: RecordId) -> Result<Vec<u8>> {
        let download_url = self.get_packfile_download_url(manifest_id).await?;
        let resp = self
            .lfs_client
            .get(download_url)
            .send()
            .instrument(tracing::trace_span!("lfs_download"))
            .await
            .map_err(reqwest_middleware::Error::without_url)?;
        let resp = handle_resp_error(resp).await?;
        Ok(resp.bytes().await.map_err(reqwest::Error::without_url)?.to_vec())
    }

    /// Build a records request for `series`.
    pub fn records(&self, series: &RecordSeriesKey) -> RecordsRequest {
        RecordsRequest {
            client: self.clone(),
            series: series.clone(),
        }
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn record_status(&self) -> Result<RecordStatus> {
        let url = self.sync_addr.append_path("api/v0/record")?;

        let resp = self.client.get(url).send().await?;
        let resp = handle_resp_error(resp).await?;

        if !ensure_version(&resp)? {
            bail!("could not sync records due to version mismatch");
        }

        let index = resp.json().await?;

        debug!("got remote index {index:?}");

        Ok(index)
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn change_password(
        &self,
        current_password: &SecretString,
        new_password: &SecretString,
    ) -> Result<()> {
        let url = self.sync_addr.append_path("account/password")?;

        let resp = self
            .client
            .patch(url)
            .json(&ChangePasswordRequest {
                current_password: current_password.clone(),
                new_password: new_password.clone(),
                totp_code: None,
            })
            .send()
            .await?;

        if resp.status() == 401 {
            bail!("current password is incorrect");
        } else if resp.status() == 403 {
            bail!("invalid login details");
        } else if resp.status() == 200 {
            Ok(())
        } else {
            bail!("Unknown error");
        }
    }

    /// Builds an authenticated client from the sync address, timeouts and headers in `settings`.
    pub async fn from_settings(settings: &Arc<Settings>) -> Result<Self> {
        let caps = caps_client(settings)?;
        Self::new(
            settings.sync_address.clone(),
            &settings.sync_auth_token().await?,
            settings.network_connect_timeout,
            settings.network_timeout,
            &settings.extra_headers,
            caps,
        )
    }
}

#[cfg(test)]
mod tests {
    use rstest::*;

    use super::*;

    #[fixture]
    fn extra_headers() -> HashMap<String, SecretString> {
        let mut extra = HashMap::new();
        extra.insert("X-Auth-Token".to_string(), "secret".into());
        extra
    }

    #[rstest]
    fn extra_headers_map_parses_headers(extra_headers: HashMap<String, SecretString>) {
        let headers = extra_headers_map(&extra_headers).unwrap();
        let value = headers.get("x-auth-token").unwrap();
        assert_eq!(value, "secret");
        assert!(value.is_sensitive());
    }

    #[rstest]
    #[case::bearer(AuthToken::Bearer("tok".into()), "Bearer tok")]
    #[case::token(AuthToken::Token("tok".into()), "Token tok")]
    fn auth_header_is_sensitive(#[case] token: AuthToken, #[case] expected: &str) {
        let header = token.to_header_value().unwrap();
        assert_eq!(header, expected);
        assert!(header.is_sensitive());
    }

    #[rstest]
    fn atuin_headers_override_extra_headers() {
        let mut extra = HashMap::new();
        extra.insert("Authorization".to_string(), "Token user-value".into());

        let mut headers = extra_headers_map(&extra).unwrap();
        headers.insert(AUTHORIZATION, "Token atuin-value".parse().unwrap());

        assert_eq!(headers.get(AUTHORIZATION).unwrap(), "Token atuin-value");
        assert_eq!(headers.get_all(AUTHORIZATION).iter().count(), 1);
    }

    #[rstest]
    fn extra_headers_map_rejects_invalid_names() {
        let mut extra = HashMap::new();
        extra.insert("bad header".to_string(), "value".into());
        assert!(extra_headers_map(&extra).is_err());
    }

    /// Serve a single connection with a canned HTTP response.
    async fn serve_one(listener: &tokio::net::TcpListener, response: String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        sock.write_all(response.as_bytes()).await.unwrap();
    }

    #[rstest]
    #[tokio::test]
    async fn cross_origin_redirects_refused_with_extra_headers(
        extra_headers: HashMap<String, SecretString>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        // A different port on the same host is a different origin
        tokio::spawn(async move {
            serve_one(
                &listener,
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/\r\nContent-Length: \
                     0\r\nConnection: close\r\n\r\n",
                    port + 1
                ),
            )
            .await;
        });

        let client = client_builder(&extra_headers).build().unwrap();
        let err = client.get(format!("http://127.0.0.1:{port}/")).send().await.unwrap_err();

        assert!(err.is_redirect(), "expected a redirect policy error: {err:?}");
    }

    #[rstest]
    #[tokio::test]
    async fn same_origin_redirects_followed_with_extra_headers(
        extra_headers: HashMap<String, SecretString>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        tokio::spawn(async move {
            serve_one(
                &listener,
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: \
                     http://127.0.0.1:{port}/ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                ),
            )
            .await;
            serve_one(
                &listener,
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
            )
            .await;
        });

        let client = client_builder(&extra_headers).build().unwrap();
        let resp = client.get(format!("http://127.0.0.1:{port}/")).send().await.unwrap();

        assert_eq!(resp.status(), 200);
        assert_eq!(resp.url().path(), "/ok");
    }

    #[rstest]
    #[tokio::test]
    async fn resp_error_omits_the_query_string() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(403)).mount(&server).await;

        let resp =
            reqwest::get(format!("{}/blob?X-Amz-Signature=sekrit", server.uri())).await.unwrap();
        let err = handle_resp_error(resp).await.unwrap_err();

        assert!(!format!("{err:#}").contains("sekrit"), "{err:#}");
    }

    /// A `sync_address` pointing at a website or a proxy's placeholder page gets a 2xx that isn't
    /// JSON; that has to read as a wrong address, not a decode error.
    #[rstest]
    #[case::empty_body("")]
    #[case::website("<!doctype html><html><body>Welcome to nginx!</body></html>")]
    #[tokio::test]
    async fn me_names_a_server_that_is_not_atuin(#[case] body: &str) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/me"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;

        let addr: Url = server.uri().parse().unwrap();
        let caps = caps_client_anonymous(&addr, &HashMap::new()).unwrap();
        let client = Client::new(
            addr.clone(),
            &AuthToken::Token("t".into()),
            Duration::from_secs(30),
            Duration::from_secs(30),
            &HashMap::new(),
            caps,
        )
        .unwrap();
        let err = client.me().await.unwrap_err().to_string();

        assert!(
            err.starts_with(&format!("{addr}api/v0/me did not respond like an Atuin")),
            "{err}"
        );
        assert!(err.contains("`sync_address`"), "{err}");
    }

    /// GUARD: one transient failure mid-upload failed the whole sync (#2967). The server ignores
    /// records it already holds, so the upload is sent again.
    #[rstest]
    #[tokio::test]
    async fn post_records_resends_after_a_transient_failure() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/record"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v0/record"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let addr: Url = server.uri().parse().unwrap();
        let caps = caps_client_anonymous(&addr, &HashMap::new()).unwrap();
        let client = Client::new(
            addr,
            &AuthToken::Token("t".into()),
            Duration::from_secs(30),
            Duration::from_secs(30),
            &HashMap::new(),
            caps,
        )
        .unwrap();

        client.post_records(&[]).await.unwrap();
    }

    #[rstest]
    #[tokio::test]
    async fn bootstrap_enables_packfiles_then_is_idempotent() {
        use atuin_domain::caps::{CapServer, CapabilitiesCap, PackfileCap};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // A server advertising PackfileCap; serve its exact wire document.
        let advertised = CapServer::new()
            .add(CapabilitiesCap { version: 1 })
            .unwrap()
            .add(PackfileCap {
                version: 1,
                record_count: 500,
            })
            .unwrap();

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/capabilities"))
            .respond_with(ResponseTemplate::new(200).set_body_string(advertised.body().to_owned()))
            .expect(1)
            .mount(&server)
            .await;

        let addr: Url = server.uri().parse().unwrap();
        let caps = caps_client_anonymous(&addr, &HashMap::new()).unwrap();
        let client = Client::new(
            addr,
            &AuthToken::Token("t".into()),
            Duration::from_secs(30),
            Duration::from_secs(30),
            &HashMap::new(),
            caps,
        )
        .unwrap();

        // The client observes the server's advertised packfile cap; a second read stays warm
        // (the mock expects a single capabilities fetch).
        assert_eq!(
            client.caps().get_server::<PackfileCap>().await.unwrap(),
            Some(PackfileCap {
                version: 1,
                record_count: 500,
            })
        );
        assert_eq!(
            client.caps().get_server::<PackfileCap>().await.unwrap(),
            Some(PackfileCap {
                version: 1,
                record_count: 500,
            })
        );
    }
}

#[cfg(test)]
mod records_stream_tests {
    use atuin_common::range::RangeExt;
    use atuin_common::utils::uuid_v7;
    use atuin_domain::record::{EncryptedData, Host, HostId, Record, RecordSeriesKey, RecordTag};
    use futures::TryStreamExt;
    use rstest::rstest;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn history_record(host: HostId, idx: u64) -> Record<EncryptedData> {
        Record::builder()
            .host(Host::new(host))
            .version("v1".into())
            .tag(RecordTag::History)
            .idx(idx)
            .data(EncryptedData {
                raw: format!("r{idx}"),
                cek: String::new(),
            })
            .build()
    }

    fn mock_client(addr: &Url) -> Client {
        let caps = caps_client_anonymous(addr, &HashMap::new()).unwrap();
        Client::new(
            addr.clone(),
            &AuthToken::Token("t".into()),
            Duration::from_secs(30),
            Duration::from_secs(30),
            &HashMap::new(),
            caps,
        )
        .unwrap()
    }

    /// A server can close an oversized request before the client receives its 413.
    #[rstest]
    #[tokio::test]
    async fn upload_pages_fit_the_standalone_limit_including_json_overhead() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/record"))
            .and(wiremock::matchers::header("content-type", "application/json"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let host = HostId(uuid_v7());
        let mut records = [history_record(host, 0), history_record(host, 1)];
        for record in &mut records {
            record.data.raw = "x".repeat(1024 * 1024);
        }
        let client = mock_client(&server.uri().parse().unwrap());
        client.post_records(&records).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        let pages: Vec<_> = requests.iter().filter(|r| r.url.path() == "/api/v0/record").collect();
        assert_eq!(pages.len(), 2);
        for (page, record) in pages.iter().zip(&records) {
            assert!(page.body.len() <= 2 * 1024 * 1024);
            assert_eq!(page.body, serde_json::to_vec(&[record]).unwrap());
        }
    }

    #[rstest]
    #[case::split_page(2, vec![vec![0, 1, 2, 3, 4], vec![0, 1], vec![2, 3, 4], vec![2], vec![3, 4]])]
    #[case::single_record_too_large(0, vec![vec![0, 1, 2, 3, 4], vec![0, 1], vec![0]])]
    #[tokio::test]
    async fn oversized_uploads_split_in_index_order(
        #[case] limit: usize,
        #[case] expected: Vec<Vec<u64>>,
    ) {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/record"))
            .respond_with(move |request: &wiremock::Request| {
                let page = request.body_json::<Vec<Record<EncryptedData>>>().unwrap();
                ResponseTemplate::new(if page.len() > limit {
                    413
                } else {
                    200
                })
            })
            .mount(&server)
            .await;

        let host = HostId(uuid_v7());
        let records: Vec<_> = (0..5).map(|i| history_record(host, i)).collect();
        let client = mock_client(&server.uri().parse().unwrap());
        let result = client.post_records(&records).await;
        if limit == 0 {
            assert!(result.unwrap_err().to_string().contains("413"));
        } else {
            result.unwrap();
        }
        let requests = server.received_requests().await.unwrap();
        let pages: Vec<Vec<_>> = requests
            .iter()
            .filter(|r| r.url.path() == "/api/v0/record")
            .map(|r| {
                r.body_json::<Vec<Record<EncryptedData>>>()
                    .unwrap()
                    .into_iter()
                    .map(|r| r.idx)
                    .collect()
            })
            .collect();
        assert_eq!(pages, expected);
    }

    /// Serve `records` in pages of `serve_size`, keyed on the `start` query param
    /// (`idx >= start ORDER BY idx ASC LIMIT count`, dense). `serve_size` may be smaller than the
    /// client's page size to emulate a server that clamps `count`. Any `start` past the end -> empty.
    async fn mount_paged(
        server: &MockServer,
        records: &[Record<EncryptedData>],
        serve_size: usize,
    ) {
        for start in (0..records.len()).step_by(serve_size) {
            let end = (start + serve_size).min(records.len());
            Mock::given(method("GET"))
                .and(path("/api/v0/record/next"))
                .and(query_param("start", start.to_string()))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(records[start..end].to_vec()),
                )
                .mount(server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(Vec::<Record<EncryptedData>>::new()),
            )
            .mount(server)
            .await;
    }

    async fn collect_idxs(
        stream: impl Stream<Item = Result<Vec<Record<EncryptedData>>>>,
    ) -> Vec<u64> {
        let pages: Vec<Vec<Record<EncryptedData>>> = stream.try_collect().await.unwrap();
        pages.into_iter().flatten().map(|r| r.idx).collect()
    }

    /// The fast path predicts offsets (`start + i * page_size`) and pipelines the fetches; every
    /// page must still be reassembled in idx order.
    #[rstest]
    #[tokio::test]
    async fn records_reassembles_pages_in_order() {
        let host = HostId(uuid_v7());
        let all: Vec<_> = (0..5).map(|i| history_record(host, i)).collect();

        let server = MockServer::start().await;
        // page_size 2 -> offsets 0, 2, 4; the last page (idx 4) is a short tail.
        mount_paged(&server, &all, 2).await;

        let addr: Url = server.uri().parse().unwrap();
        let client = mock_client(&addr);

        let idxs = collect_idxs(
            client
                .records(&RecordSeriesKey::new(host, RecordTag::History))
                .stream((0..5).chunks(2)),
        )
        .await;
        assert_eq!(idxs, vec![0, 1, 2, 3, 4]);
    }

    /// GUARD: a server that clamps `count` below the client's `page_size` returns a short page
    /// *mid-stream*. The predicted offsets past it would skip records, so the stream must detect the
    /// short page and finish serially from the real progress -- losing nothing.
    #[rstest]
    #[tokio::test]
    async fn records_recovers_from_a_short_midstream_page() {
        let host = HostId(uuid_v7());
        let all: Vec<_> = (0..6).map(|i| history_record(host, i)).collect();

        let server = MockServer::start().await;
        // Client asks for page_size 4, but the server only ever returns 2 (a clamp). Predicted
        // offsets would be 0 and 4, skipping idx 2..4 -- the guard must recover them.
        mount_paged(&server, &all, 2).await;

        let addr: Url = server.uri().parse().unwrap();
        let client = mock_client(&addr);

        let idxs = collect_idxs(
            client
                .records(&RecordSeriesKey::new(host, RecordTag::History))
                .stream((0..6).chunks(4)),
        )
        .await;
        assert_eq!(idxs, vec![0, 1, 2, 3, 4, 5], "a short mid-stream page must not skip records");
    }

    #[rstest]
    #[tokio::test]
    async fn records_yields_nothing_when_server_is_empty() {
        let host = HostId(uuid_v7());

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(Vec::<Record<EncryptedData>>::new()),
            )
            .mount(&server)
            .await;

        let addr: Url = server.uri().parse().unwrap();
        let client = mock_client(&addr);

        let idxs = collect_idxs(
            client
                .records(&RecordSeriesKey::new(host, RecordTag::History))
                .stream((0..10).chunks(4)),
        )
        .await;
        assert!(idxs.is_empty(), "an empty server must yield no records");
    }
}

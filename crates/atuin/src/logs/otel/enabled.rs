//! The real OpenTelemetry exporter, compiled in with the `profiling-traced` feature.

use std::env::VarError;
use std::ffi::OsString;
use std::str::FromStr;

use atuin_common::userio::log::UserFilterExt as _;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::{ExporterBuildError, WithExportConfig as _};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::registry::LookupSpan;
use url::Url;

use crate::i18n::fl;

#[derive(Debug, thiserror::Error)]
pub enum OtelCtxEnableError {
    #[error("{}", fl!("otel-url-not-utf8"))]
    NonUtf8EnvVar(OsString),
    #[error("{}", fl!("otel-url-invalid", error = .0.to_string()))]
    InvalidUrl(#[from] url::ParseError),
    #[error("{}", fl!("otel-url-not-http"))]
    NonHttpUrl,
    #[error("{}", fl!("otel-exporter-build-failed", error = .0.to_string()))]
    ExporterBuild(#[from] ExporterBuildError),
}

fn traces_endpoint(raw: &str) -> Result<String, OtelCtxEnableError> {
    // TODO(markovejnovic): A better env library could also handle this.
    // TODO(markovejnovic): I want an HttpUrl type so bad...
    let mut otel_url = Url::from_str(raw)?;
    if !(otel_url.scheme() == "http" || otel_url.scheme() == "https") {
        return Err(OtelCtxEnableError::NonHttpUrl);
    }

    let needs_traces = !otel_url.path().trim_end_matches('/').ends_with("/v1/traces");

    {
        let mut segments =
            otel_url.path_segments_mut().expect("checked above that it's an http url");
        segments.pop_if_empty();
        if needs_traces {
            segments.extend(["v1", "traces"]);
        }
    }

    Ok(otel_url.into())
}

pub struct OtelCtx {
    provider: opentelemetry_sdk::trace::SdkTracerProvider,
}

impl OtelCtx {
    /// Try to enable the opentelemetry logging context, if it was requested through the
    /// `ATUIN_OTEL` environment variable.
    pub fn try_enable(service_name: &'static str) -> Result<Option<Self>, OtelCtxEnableError> {
        // TODO(markovejnovic): We should really have our own env-var parsing logic to avoid
        // this annoying error handling here.
        let otel_env: Option<String> = match atuin_common::env::var("ATUIN_OTEL") {
            Ok(v) => Some(v),
            Err(e) => match e {
                VarError::NotPresent => None,
                VarError::NotUnicode(e) => {
                    return Err(OtelCtxEnableError::NonUtf8EnvVar(e));
                }
            },
        };

        let otel_env: String = match otel_env {
            Some(var) => var,
            None => {
                return Ok(None);
            }
        };

        let endpoint = traces_endpoint(&otel_env)?;

        let exporter = opentelemetry_otlp::SpanExporter::builder()
            .with_http()
            .with_protocol(opentelemetry_otlp::Protocol::HttpBinary)
            .with_endpoint(endpoint)
            .build()?;

        let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
            .with_batch_exporter(exporter)
            .with_resource(
                opentelemetry_sdk::Resource::builder().with_service_name(service_name).build(),
            )
            .build();

        Ok(Some(Self { provider }))
    }

    /// The [`tracing_opentelemetry`] layer that exports spans through this context.
    pub fn layer<S>(&self, service_name: &'static str) -> impl Layer<S> + Send + Sync
    where
        S: tracing::Subscriber + for<'a> LookupSpan<'a> + Send + Sync,
    {
        tracing_opentelemetry::layer()
            .with_tracer(self.provider.tracer(service_name))
            .with_context_activation(false)
            .with_filter(Targets::new().with_default(LevelFilter::TRACE).without_user_messages())
    }
}

impl Drop for OtelCtx {
    fn drop(&mut self) {
        if let Err(err) = self.provider.force_flush() {
            // Intentional eprintln! here since we cannot safely use error!
            eprintln!("Unexpected error flushing OTEL spans: {err}");
        }

        if let Err(err) = self.provider.shutdown() {
            // Intentional eprintln! here since we cannot safely use error!
            eprintln!("Unexpected error shutting down the OTEL tracc provider: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::traces_endpoint;

    #[rstest]
    #[case("http://localhost:4318", "http://localhost:4318/v1/traces")]
    #[case("http://localhost:4318/", "http://localhost:4318/v1/traces")]
    #[case("http://localhost:4318/v1/traces", "http://localhost:4318/v1/traces")]
    #[case("http://localhost:4318/v1/traces/", "http://localhost:4318/v1/traces")]
    #[case("https://collector.example.com/otlp/", "https://collector.example.com/otlp/v1/traces")]
    fn traces_endpoint_appends_the_traces_path_once(#[case] raw: &str, #[case] expected: &str) {
        assert_eq!(traces_endpoint(raw).unwrap(), expected);
    }
}

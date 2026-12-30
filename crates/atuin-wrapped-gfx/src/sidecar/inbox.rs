//! `awg-stdin`: the parent's messages, one JSON line each.

use std::io::{self, BufRead, BufReader, Read};
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

use atuin_wrapped_film::wire::ToSidecar;

use crate::play::event::Event;
use crate::term::ThreadRole;
use crate::term::restore::thread_name;

/// Longer lines are a protocol error (design 01 §1.3).
const MAX_LINE_BYTES: u64 = 16 << 20;

/// A line from the parent that isn't a message.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProtocolError {
    #[error("line {line} from atuin is longer than 16 MiB")]
    TooLong {
        line: u64,
    },
    #[error("the {kind} message on line {line} from atuin doesn't parse: {source}")]
    Parse {
        line: u64,
        /// Its `t`, or `unknown` when the line has none.
        kind: String,
        #[source]
        source: serde_json::Error,
    },
}

/// Spawns `awg-stdin`: JSON lines from `input` as `Event::Parent`, end of file as
/// `Event::ParentGone`. A line that isn't a message goes to `fault`, then `ParentGone`: the
/// player stops as it would for `stop`, and `play` says why.
///
/// # Errors
/// The thread could not start.
pub(crate) fn spawn(
    input: impl Read + Send + 'static,
    events: Sender<Event>,
    fault: Arc<OnceLock<ProtocolError>>,
) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name(thread_name(ThreadRole::Stdin).to_owned()).spawn(move || {
        if let Err(err) = read(BufReader::new(input), &events) {
            tracing::warn!(%err, "atuin sent a line that isn't a message");
            let _ = fault.set(err);
        }
        let _ = events.send(Event::ParentGone);
    })
}

/// Sends every message of `input` until end of file, a read error or a protocol error.
fn read(mut input: impl BufRead, events: &Sender<Event>) -> Result<(), ProtocolError> {
    let mut buffer = Vec::new();
    for line in 1.. {
        buffer.clear();
        // One byte past the limit tells a line of exactly 16 MiB from a longer one.
        let read = (&mut input).take(MAX_LINE_BYTES + 1).read_until(b'\n', &mut buffer);
        match read {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(err) => {
                tracing::debug!(%err, "stdin failed; the parent is gone");
                return Ok(());
            }
        }
        let text = buffer.strip_suffix(b"\n").unwrap_or(&buffer);
        if u64::try_from(text.len()).unwrap_or(u64::MAX) > MAX_LINE_BYTES {
            return Err(ProtocolError::TooLong { line });
        }
        if text.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let message =
            serde_json::from_slice::<ToSidecar>(text).map_err(|source| ProtocolError::Parse {
                line,
                kind: kind(text),
                source,
            })?;
        if events.send(Event::Parent(message)).is_err() {
            return Ok(());
        }
    }
    Ok(())
}

/// The `t` of a line that didn't parse as a message, for the error.
fn kind(text: &[u8]) -> String {
    #[derive(serde::Deserialize)]
    struct Tagged {
        t: String,
    }
    serde_json::from_slice::<Tagged>(text).map_or_else(|_| "unknown".to_owned(), |it| it.t)
}

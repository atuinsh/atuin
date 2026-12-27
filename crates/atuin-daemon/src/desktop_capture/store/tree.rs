//! Expands the stored contents of a segment back into encoded trees.

use atuin_desktop_capture::ContentHash;

use super::delta::{self, Compressed};
use super::keyspaces::{ContentValue, Reader};
use super::model::{ContentKey, StoreError};

/// How often a segment stores a whole tree: its first distinct content, and every 32nd after.
pub const WHOLE_EVERY: u32 = 32;

/// A content with its expanded tree.
#[derive(Debug)]
pub struct Expanded {
    pub hash: ContentHash,
    /// The encoded tree.
    pub tree: Vec<u8>,
}

/// The encoded tree of a content, expanded from the nearest whole tree before it.
pub fn tree(reader: &Reader<'_>, key: ContentKey) -> Result<Vec<u8>, StoreError> {
    let mut last = None;
    let mut spare = Vec::new();
    let _ = expand_into(reader, key, &mut last, &mut spare)?;
    Ok(last.expect("expand_into populates last on success").tree)
}

/// Expands `key` into `last`, using `last` as the delta base when it lies on `key`'s chain, and
/// reusing `spare` as a ping-pong buffer across delta steps.
///
/// When `last` already holds `key.hash`, returns the cached bytes without reading or decompressing
/// again.
pub fn expand_into<'a>(
    reader: &Reader<'_>,
    key: ContentKey,
    last: &'a mut Option<Expanded>,
    spare: &mut Vec<u8>,
) -> Result<&'a [u8], StoreError> {
    if last.as_ref().is_some_and(|known| known.hash == key.hash) {
        return Ok(&last.as_ref().expect("checked above").tree);
    }
    let mut chain: Vec<ContentValue> = Vec::new();
    let mut hash = key.hash;
    let mut matched_last = false;
    loop {
        let value = reader.content(ContentKey {
            segment: key.segment,
            hash,
        })?;
        let next = value.view()?.base;
        chain.push(value);
        match next {
            None => break,
            Some(next) if last.as_ref().is_some_and(|known| known.hash == next) => {
                matched_last = true;
                break;
            }
            Some(_) if chain.len() >= WHOLE_EVERY as usize => {
                return Err(StoreError::Corrupt("a delta chain is too long"));
            }
            Some(next) => hash = next,
        }
    }
    let mut values = chain.iter().rev();
    let first = values.next().ok_or(StoreError::Corrupt("a content is missing"))?;
    let base = matched_last.then(|| last.as_ref().expect("matched above").tree.as_slice());
    expand(reader, first, base, spare)?;
    // Once the first step succeeds, the previous `last` buffer is free to serve as the ping-pong
    // buffer for the remaining chain steps.
    let mut current = std::mem::take(spare);
    let mut other = last.take().map_or_else(Vec::new, |old| old.tree);
    for value in values {
        if let Err(err) = expand(reader, value, Some(&current), &mut other) {
            *spare = current;
            return Err(err);
        }
        std::mem::swap(&mut current, &mut other);
    }
    *spare = other;
    *last = Some(Expanded {
        hash: key.hash,
        tree: current,
    });
    Ok(&last.as_ref().expect("populated above").tree)
}

fn expand(
    reader: &Reader<'_>,
    value: &ContentValue,
    base: Option<&[u8]>,
    out: &mut Vec<u8>,
) -> Result<(), StoreError> {
    reader.count_expansion();
    let stored = value.view()?;
    let compressed = match (stored.base, base) {
        (Some(_), Some(base)) => Compressed::Delta {
            bytes: stored.bytes,
            base,
        },
        (None, None) => Compressed::Whole(stored.bytes),
        (Some(_), None) => return Err(StoreError::Corrupt("a delta is missing its base")),
        (None, Some(_)) => return Err(StoreError::Corrupt("a whole tree was given a base")),
    };
    delta::expand(compressed, out)
}

//! The seed of the typing jitter.

use xxhash_rust::xxh3::Xxh3Default;

use crate::command::client::wrapped::player::prose::{Piece, Prose};
use crate::command::client::wrapped::player::script::{ListItem, Step};

/// The seed of the typing jitter, which depends only on the text of the screen.
///
/// The seed covers every option of every choice, so answering a choice keeps the times of
/// everything before the choice.
pub fn seed(steps: &[Step]) -> u64 {
    let mut hasher = Xxh3Default::new();
    hash_steps(steps, &mut hasher);
    hasher.digest()
}

fn hash_steps(steps: &[Step], hasher: &mut Xxh3Default) {
    for step in steps {
        match step {
            Step::Line(prose)
            | Step::Heading(prose)
            | Step::Subtitle(prose)
            | Step::Boxed { prose, .. } => hash_prose(prose, hasher),
            Step::Quote(quotation) => {
                hash_prose(&quotation.words, hasher);
                hash_prose(&quotation.attribution, hasher);
            }
            Step::Reveal { lead, prose, .. } => {
                lead.iter().chain([prose]).for_each(|prose| hash_prose(prose, hasher));
            }
            Step::Columns(columns) => {
                for list in &columns.lists {
                    hash_prose(&list.title, hasher);
                    for part in list.items.iter().flat_map(ListItem::parts) {
                        hash_prose(part, hasher);
                    }
                }
            }
            Step::Choice(choice) => {
                for option in &choice.options {
                    hasher.update(option.label.as_bytes());
                    hash_steps(&option.then, hasher);
                }
            }
            Step::Blank
            | Step::Pause(_)
            | Step::NewScreen
            | Step::Engulf(_)
            | Step::WaitForKey
            | Step::Art(_)
            | Step::Game(_)
            | Step::Ticker(_) => {}
        }
    }
}

fn hash_prose(prose: &Prose, hasher: &mut Xxh3Default) {
    for piece in prose.pieces() {
        if let Piece::Text { text, .. } = piece {
            hasher.update(text.as_bytes());
        }
    }
}

//! Storage of the ids that harnesses give model calls, once for all the messages that share an id.

use rusqlite::Connection;

use super::DbError;
use super::query::{query, query_scalar};

/// Returns the id of the `turn_ids` row that holds `turn_id`, and adds the row first if no row
/// holds it. Returns `None` if `turn_id` is `None`.
pub(super) fn id(conn: &Connection, turn_id: Option<&str>) -> Result<Option<i64>, DbError> {
    let Some(turn_id) = turn_id else {
        return Ok(None);
    };
    let found = query_scalar("SELECT id FROM turn_ids WHERE value = ?")
        .bind(turn_id)
        .fetch_optional(conn)?;
    match found {
        Some(id) => Ok(Some(id)),
        None => Ok(Some(
            query("INSERT INTO turn_ids (value) VALUES (?)")
                .bind(turn_id)
                .execute(conn)?
                .last_insert_rowid(),
        )),
    }
}

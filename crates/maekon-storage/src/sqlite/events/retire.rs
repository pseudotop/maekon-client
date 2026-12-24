use rusqlite::{params_from_iter, Connection};

use crate::error::StorageError;

/// Mark pending events as sent and return the ids that were still pending.
///
/// One statement changes and reports the rows, so of two callers that hold the
/// same id only the first one gets it back.
pub(super) fn run(conn: &Connection, ids: &[String]) -> Result<Vec<String>, StorageError> {
    let placeholders = vec!["?"; ids.len()].join(", ");
    let sql = format!(
        "UPDATE events SET is_sent = 1 \
         WHERE is_sent = 0 AND event_id IN ({placeholders}) RETURNING event_id"
    );
    conn.prepare(&sql)
        .and_then(|mut stmt| {
            stmt.query_map(params_from_iter(ids), |row| row.get(0))?
                .collect()
        })
        .map_err(|e| StorageError::Internal(format!("Failed to retire events: {e}")))
}

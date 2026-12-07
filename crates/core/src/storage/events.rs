use super::{Database, StorageError};
use crate::{clock::Clock, id::IdSource};
use protocol::{Event, EventCursor, EventId, EventKind, Timestamp};
use rusqlite::{Transaction, params};

impl Database {
    /// Appends an event inside the caller's transaction, alongside the change it describes.
    pub fn append_event(
        transaction: &Transaction<'_>,
        ids: &impl IdSource,
        clock: &impl Clock,
        kind: EventKind,
    ) -> Result<EventCursor, StorageError> {
        transaction.execute(
            "INSERT INTO events (id, recorded_at, kind_json) VALUES (?1, ?2, ?3)",
            params![
                EventId::new(ids.next_uuid()).to_string(),
                clock.now().0,
                serde_json::to_string(&kind)?
            ],
        )?;
        Ok(EventCursor(transaction.last_insert_rowid()))
    }

    /// Up to `limit` events after `cursor`, oldest first.
    pub fn events_after(
        &self,
        cursor: EventCursor,
        limit: u32,
    ) -> Result<Vec<Event>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT cursor, id, recorded_at, kind_json FROM events
             WHERE cursor > ?1 ORDER BY cursor LIMIT ?2",
        )?;
        let mut rows = statement.query(params![cursor.0, limit])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(1)?;
            let kind: String = row.get(3)?;
            events.push(Event {
                cursor: EventCursor(row.get(0)?),
                id: id.parse().map_err(|_| StorageError::Identifier(id))?,
                recorded_at: Timestamp(row.get(2)?),
                kind: serde_json::from_str(&kind)?,
            });
        }
        Ok(events)
    }
}

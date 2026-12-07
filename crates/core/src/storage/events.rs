use super::{Database, StorageError, Tx, parse_id};
use protocol::{Event, EventCursor, EventId, EventKind, Timestamp};
use rusqlite::params;

impl Tx<'_> {
    /// Appends an event alongside the change it describes.
    pub fn event(&self, kind: EventKind) -> Result<EventCursor, StorageError> {
        self.execute(
            "INSERT INTO events (id, recorded_at, kind_json) VALUES (?1, ?2, ?3)",
            params![
                EventId::new(self.new_id()).to_string(),
                self.now().0,
                serde_json::to_string(&kind)?
            ],
        )?;
        let cursor = EventCursor(self.last_insert_rowid());
        self.last_event.set(Some(cursor));
        Ok(cursor)
    }
}

impl Database {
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
            let kind: String = row.get(3)?;
            events.push(Event {
                cursor: EventCursor(row.get(0)?),
                id: parse_id(row.get(1)?)?,
                recorded_at: Timestamp(row.get(2)?),
                kind: serde_json::from_str(&kind)?,
            });
        }
        Ok(events)
    }
}

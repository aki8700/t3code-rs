use super::*;
use t3_core::NotificationItem;

impl SqliteStore {
    pub async fn record_notification(
        &self,
        mut item: NotificationItem,
    ) -> CoreResult<Option<NotificationItem>> {
        self.with_writer(move |connection| {
            let seq = connection.query_row(
                "INSERT OR IGNORE INTO notifications (dedupe_key, kind, thread_id, title, body, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING seq",
                params![item.dedupe_key, item.kind, item.thread_id.map(|id| id.to_string()),
                    item.title, item.body, timestamp(item.created_at)],
                |row| row.get(0),
            ).optional().map_err(storage_error)?;
            Ok(seq.map(|seq| {
                item.seq = seq;
                item
            }))
        }).await
    }

    pub async fn list_notifications(
        &self,
        since_seq: i64,
        limit: usize,
    ) -> CoreResult<Vec<NotificationItem>> {
        self.with_reader(move |connection| {
            query_all(
                connection,
                "SELECT seq, dedupe_key, kind, thread_id, title, body, created_at
                 FROM notifications WHERE seq > ?1 ORDER BY seq LIMIT ?2",
                params![since_seq, sql_limit(limit)],
                |row| {
                    Ok(NotificationItem {
                        seq: row.get(0)?,
                        dedupe_key: row.get(1)?,
                        kind: row.get(2)?,
                        thread_id: parse_optional(row, 3)?,
                        title: row.get(4)?,
                        body: row.get(5)?,
                        created_at: parse(row, 6)?,
                    })
                },
            )
        })
        .await
    }
}

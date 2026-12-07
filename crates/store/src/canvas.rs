use super::*;
use t3_core::CanvasFrame;

pub const MAX_CANVAS_FRAMES_PER_THREAD: usize = 200;
pub const MAX_CANVAS_FRAME_BYTES: usize = 2 * 1024 * 1024;

impl SqliteStore {
    pub async fn put_canvas_frame(
        &self,
        mut frame: CanvasFrame,
        content: Vec<u8>,
    ) -> CoreResult<CanvasFrame> {
        if content.len() > MAX_CANVAS_FRAME_BYTES {
            return Err(CoreError::InvalidArgument(
                "canvas frame exceeds 2 MiB".into(),
            ));
        }
        if ![frame.x, frame.y, frame.w, frame.h]
            .into_iter()
            .all(f64::is_finite)
        {
            return Err(CoreError::InvalidArgument(
                "canvas geometry must be finite".into(),
            ));
        }
        let level = self.storage_cfg.zstd_level;
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
                let thread_id = frame.thread_id.to_string();
                let (count, revision): (usize, Option<u64>) = tx.query_row(
                    "SELECT count(*), max(CASE WHEN frame_id = ?2 THEN revision END)
                     FROM canvas_frames WHERE thread_id = ?1",
                    params![thread_id, frame.frame_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                ).map_err(storage_error)?;
                if revision.is_none() && count >= MAX_CANVAS_FRAMES_PER_THREAD {
                    return Err(CoreError::Conflict("canvas frame limit reached".into()));
                }
                frame.revision = revision.unwrap_or_default() + 1;
                frame.updated_at = Utc::now();
                (frame.blob_hash, _) = store_blob(tx, &content, level)?;
                tx.execute(
                    "INSERT INTO canvas_frames
                     (thread_id, frame_id, revision, title, mime_type, blob_hash, x, y, w, h, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                     ON CONFLICT(thread_id, frame_id) DO UPDATE SET revision = excluded.revision,
                         title = excluded.title, mime_type = excluded.mime_type, blob_hash = excluded.blob_hash,
                         x = excluded.x, y = excluded.y, w = excluded.w, h = excluded.h, updated_at = excluded.updated_at",
                    params![thread_id, frame.frame_id, frame.revision, frame.title, frame.mime_type,
                        frame.blob_hash, frame.x, frame.y, frame.w, frame.h, timestamp(frame.updated_at)],
                ).map_err(storage_error)?;
                Ok(frame)
            })
        }).await
    }

    pub async fn list_canvas_frames(&self, thread_id: Uuid) -> CoreResult<Vec<CanvasFrame>> {
        self.with_reader(move |connection| {
            query_all(
                connection,
                "SELECT frame_id, revision, title, mime_type, blob_hash, x, y, w, h, updated_at
                 FROM canvas_frames WHERE thread_id = ?1 ORDER BY frame_id",
                [thread_id.to_string()],
                |row| {
                    Ok(CanvasFrame {
                        thread_id,
                        frame_id: row.get(0)?,
                        revision: row.get(1)?,
                        title: row.get(2)?,
                        mime_type: row.get(3)?,
                        blob_hash: row.get(4)?,
                        x: row.get(5)?,
                        y: row.get(6)?,
                        w: row.get(7)?,
                        h: row.get(8)?,
                        updated_at: parse(row, 9)?,
                    })
                },
            )
        })
        .await
    }

    pub async fn get_canvas_frame_content(
        &self,
        thread_id: Uuid,
        frame_id: String,
    ) -> CoreResult<Option<Vec<u8>>> {
        self.with_reader(move |connection| {
            let data: Option<Vec<u8>> = connection
                .query_row(
                    "SELECT blob.zstd_data FROM canvas_frames AS frame
                 JOIN blob_store AS blob ON blob.hash = frame.blob_hash
                 WHERE frame.thread_id = ?1 AND frame.frame_id = ?2",
                    params![thread_id.to_string(), frame_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage_error)?;
            data.map(|data| {
                zstd::bulk::decompress(&data, MAX_CANVAS_FRAME_BYTES).map_err(storage_error)
            })
            .transpose()
        })
        .await
    }

    pub async fn delete_canvas_frame(&self, thread_id: Uuid, frame_id: String) -> CoreResult<bool> {
        self.with_writer(move |connection| {
            connection
                .execute(
                    "DELETE FROM canvas_frames WHERE thread_id = ?1 AND frame_id = ?2",
                    params![thread_id.to_string(), frame_id],
                )
                .map(|changed| changed != 0)
                .map_err(storage_error)
        })
        .await
    }
}

use super::*;
use t3_core::PersistedProviderHold;

impl SqliteStore {
    pub async fn upsert_provider_hold(&self, hold: PersistedProviderHold) -> CoreResult<()> {
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
                tx.execute(
                    "INSERT INTO provider_holds (provider, model, until_at, reason, failure_class, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(provider, model) DO UPDATE SET until_at = excluded.until_at,
                         reason = excluded.reason, failure_class = excluded.failure_class,
                         updated_at = excluded.updated_at
                     WHERE excluded.until_at >= provider_holds.until_at",
                    params![encode(&hold.provider)?, hold.model.as_deref().unwrap_or_default(),
                        timestamp(hold.until), hold.reason, hold.failure_class, timestamp(hold.updated_at)],
                ).map_err(storage_error)?;
                Ok(())
            })
        }).await
    }

    pub async fn list_active_provider_holds(
        &self,
        now: DateTime<Utc>,
    ) -> CoreResult<Vec<PersistedProviderHold>> {
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
                tx.execute(
                    "DELETE FROM provider_holds WHERE until_at <= ?1",
                    [timestamp(now)],
                )
                .map_err(storage_error)?;
                query_all(
                    tx,
                    "SELECT provider, model, until_at, reason, failure_class, updated_at
                     FROM provider_holds ORDER BY provider, model",
                    [],
                    |row| {
                        let model: String = row.get(1)?;
                        Ok(PersistedProviderHold {
                            provider: decode(row, 0)?,
                            model: (!model.is_empty()).then_some(model),
                            until: parse(row, 2)?,
                            reason: row.get(3)?,
                            failure_class: row.get(4)?,
                            updated_at: parse(row, 5)?,
                        })
                    },
                )
            })
        })
        .await
    }

    pub async fn delete_provider_hold(
        &self,
        provider: ProviderId,
        model: Option<String>,
    ) -> CoreResult<bool> {
        self.with_writer(move |connection| {
            connection
                .execute(
                    "DELETE FROM provider_holds WHERE provider = ?1 AND model = ?2",
                    params![encode(&provider)?, model.unwrap_or_default()],
                )
                .map(|changed| changed != 0)
                .map_err(storage_error)
        })
        .await
    }
}

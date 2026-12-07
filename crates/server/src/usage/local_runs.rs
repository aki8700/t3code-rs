use std::path::Path;

use chrono::{DateTime, Utc};
use t3_core::{CoreResult, ProviderId};

use super::{Sample, pricing::Tokens};

pub(super) struct LocalRun {
    pub(super) provider: ProviderId,
    pub(super) session: String,
    pub(super) sample: Sample,
}

pub(super) fn read_local_runs(path: &Path, since: DateTime<Utc>) -> CoreResult<Vec<LocalRun>> {
    let records = t3_store::read_local_runs(path, since)?;
    Ok(records
        .into_iter()
        .map(|record| LocalRun {
            provider: record.provider,
            session: record.session,
            sample: Sample {
                at: record.at,
                model: record.model,
                tokens: Tokens {
                    input_tokens: record.tokens.input_tokens,
                    output_tokens: record.tokens.output_tokens,
                    cache_read_tokens: record.tokens.cache_read_tokens,
                    cache_write_tokens: record.tokens.cache_write_tokens,
                    reasoning_tokens: record.tokens.reasoning_tokens,
                },
            },
        })
        .collect())
}

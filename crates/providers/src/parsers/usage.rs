use serde_json::Value;

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct UsageFields {
    pub(super) input_tokens: Option<u64>,
    pub(super) cache_read_tokens: Option<u64>,
    pub(super) cache_creation_tokens: Option<u64>,
    pub(super) output_tokens: Option<u64>,
    pub(super) reasoning_tokens: Option<u64>,
}

impl UsageFields {
    pub(super) fn has_any(self) -> bool {
        self.input_tokens.is_some()
            || self.cache_read_tokens.is_some()
            || self.cache_creation_tokens.is_some()
            || self.output_tokens.is_some()
            || self.reasoning_tokens.is_some()
    }

    pub(super) fn add(self, other: Self) -> Self {
        fn add_known(left: Option<u64>, right: Option<u64>) -> Option<u64> {
            match (left, right) {
                (Some(left), Some(right)) => Some(left.saturating_add(right)),
                (Some(value), None) | (None, Some(value)) => Some(value),
                (None, None) => None,
            }
        }
        Self {
            input_tokens: add_known(self.input_tokens, other.input_tokens),
            cache_read_tokens: add_known(self.cache_read_tokens, other.cache_read_tokens),
            cache_creation_tokens: add_known(
                self.cache_creation_tokens,
                other.cache_creation_tokens,
            ),
            output_tokens: add_known(self.output_tokens, other.output_tokens),
            reasoning_tokens: add_known(self.reasoning_tokens, other.reasoning_tokens),
        }
    }

    pub(super) fn delta(self, before: Self) -> Self {
        fn delta_count(current: Option<u64>, previous: Option<u64>) -> Option<u64> {
            current.map(|current| match previous {
                Some(previous) if current >= previous => current - previous,
                Some(_) | None => current,
            })
        }
        Self {
            input_tokens: delta_count(self.input_tokens, before.input_tokens),
            cache_read_tokens: delta_count(self.cache_read_tokens, before.cache_read_tokens),
            cache_creation_tokens: delta_count(
                self.cache_creation_tokens,
                before.cache_creation_tokens,
            ),
            output_tokens: delta_count(self.output_tokens, before.output_tokens),
            reasoning_tokens: delta_count(self.reasoning_tokens, before.reasoning_tokens),
        }
    }

    pub(super) fn as_claude_value(self) -> Value {
        let mut value = serde_json::Map::new();
        if let Some(input) = self.input_tokens {
            value.insert("input_tokens".into(), input.into());
        }
        if let Some(cache_read) = self.cache_read_tokens {
            value.insert("cache_read_input_tokens".into(), cache_read.into());
        }
        if let Some(cache_creation) = self.cache_creation_tokens {
            value.insert("cache_creation_input_tokens".into(), cache_creation.into());
        }
        if let Some(output) = self.output_tokens {
            value.insert("output_tokens".into(), output.into());
        }
        if let Some(reasoning) = self.reasoning_tokens {
            value.insert("reasoning_tokens".into(), reasoning.into());
        }
        Value::Object(value)
    }
}

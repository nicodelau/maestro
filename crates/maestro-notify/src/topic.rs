use maestro_core::{ErrorCode, MaestroError, Result};

const TOPIC_PREFIX: &str = "mae-";
const TOPIC_RANDOM_BYTES: usize = 16;

/// Generates a random 128-bit ntfy topic formatted as `mae-<32 lowercase hex>`.
pub fn generate_topic() -> Result<String> {
    let mut bytes = [0u8; TOPIC_RANDOM_BYTES];
    getrandom::getrandom(&mut bytes).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("failed to generate random ntfy topic: {err}"),
        )
    })?;

    let mut out = String::with_capacity(TOPIC_PREFIX.len() + TOPIC_RANDOM_BYTES * 2);
    out.push_str(TOPIC_PREFIX);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

pub(crate) fn is_valid_topic(topic: &str) -> bool {
    let trimmed = topic.trim();
    !trimmed.is_empty()
        && trimmed.len() == topic.len()
        && !trimmed.contains('/')
        && !trimmed.chars().any(char::is_whitespace)
}

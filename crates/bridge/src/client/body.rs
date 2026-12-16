//! Reads an answer's body within a limit, never holding more than the limit in memory.

use std::time::Duration;

use super::CallError;

/// The whole body, or `TooLarge` as soon as it passes `limit`: at once when `Content-Length`
/// says so, otherwise at the chunk that crosses it, and the rest is never read. The response is
/// then dropped, which closes its connection instead of returning it to the pool.
pub(crate) async fn read_limited(
    mut response: reqwest::Response,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>, CallError> {
    let too_large = CallError::TooLarge { limit };
    if response
        .content_length()
        .is_some_and(|length| usize::try_from(length).map_or(true, |length| length > limit))
    {
        return Err(too_large);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| CallError::from_reqwest(&e, timeout))?
    {
        if body.len().saturating_add(chunk.len()) > limit {
            return Err(too_large);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

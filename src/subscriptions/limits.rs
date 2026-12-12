//! Admission bounds avoid constructing a second unbounded serialization buffer.
use crate::{Error, Result};
use std::io::{self, Write};
struct Budget(usize);
impl Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or_else(|| io::Error::other("Subscription serialization limit"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
pub(crate) fn check(value: &impl serde::Serialize, limit: usize) -> Result<()> {
    serde_json::to_writer(Budget(limit), value).map_err(|_| Error::client("Subscription serialization limit exceeded"))
}
/// A cooperative deadline drops only the owned operation future. Previously
/// completed external writes/deliveries remain; no detached finalizer is spawned.
pub(crate) async fn deadline<T>(future: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(std::time::Duration::from_secs(30), future)
        .await
        .map_err(|_| Error::internal("Subscription operation deadline exceeded"))?
}

pub(crate) fn subscriber(record: &super::Subscriber) -> Result<()> {
    if record.channel.is_empty()
        || record.channel.len() > 200
        || !record
            .channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-=@,.;".contains(&b))
        || record.field.is_empty()
        || record.field.len() > 128
    {
        return Err(Error::internal("Invalid subscriber identity"));
    }
    check(&record.context, 8192)?;
    check(record, 65536)
}

//! Task-local capture of package diagnostics; no global subscriber or logging dependency.
use std::sync::{Arc, Mutex};
#[derive(Clone, Default)]
pub struct PackageLogs(pub Arc<Mutex<String>>);
struct Fields<'a>(&'a mut String);
impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, _: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write;
        write!(self.0, "{value:?}").unwrap();
    }
}
impl tracing::Subscriber for PackageLogs {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        // Framework-owned telemetry/export policy is a separate boundary.
        if event.metadata().target().starts_with("laravel_lighthouse") {
            event.record(&mut Fields(&mut self.0.lock().unwrap()));
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

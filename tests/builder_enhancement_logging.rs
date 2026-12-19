//! Scoped log capture is isolated because tracing callsite interest is process-global.
#![cfg(all(feature = "laravel", feature = "search"))]

mod common;

use laravel::testing::prelude::*;
use laravel_lighthouse::{AssertsGraphQL, MakesGraphQLRequests};

#[laravel::test]
async fn enhancement_internal_logs_and_debug_errors_exclude_captured_values() {
    use std::sync::{Arc, Mutex};
    use tracing::instrument::WithSubscriber;

    #[derive(Clone)]
    struct Capture(Arc<Mutex<String>>);
    impl tracing::field::Visit for Capture {
        fn record_debug(&mut self, _: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.lock().unwrap().push_str(&format!("{value:?} "));
        }
    }
    impl tracing::Subscriber for Capture {
        fn enabled(&self, metadata: &tracing::Metadata) -> bool {
            metadata.target().starts_with("laravel_lighthouse")
        }
        fn new_span(&self, _: &tracing::span::Attributes) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event) {
            event.record(&mut self.clone());
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }
    let captured = Arc::new(Mutex::new(String::new()));
    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"
            type Query { report(title: String! @eq(key: "missing_column")): Report @field(resolver: "Report") }
            type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
        "#,
        )
        .resolver("Report", |info| async move {
            let query = common::Post::query()
                .filter(common::Post::user_id.eq(1))
                .order_by(common::Post::id);
            let query = info.enhance_builder(query, &[])?;
            let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
            let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
            Ok(json!({ "rows": rows, "total": total }))
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let response = async {
        app.graphql(r#"{ report(title: "private-marker-987") { total } }"#)
            .await
    }
    .with_subscriber(Capture(Arc::clone(&captured)))
    .await;
    response.assert_graphql_error_message("Internal server error");
    let logs = captured.lock().unwrap();
    assert!(
        logs.contains("Query enhancement requires"),
        "must capture the actual internal error event"
    );
    assert!(!logs.contains("private-marker-987"));
    assert!(!logs.contains("missing_column"));
    assert!(!response.json().to_string().contains("private-marker-987"));
}

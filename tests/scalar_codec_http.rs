//! Scalar codecs over the provider's HTTP route, single and batched.
#![cfg(feature = "laravel")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::config::database::ConnectionConfig;
use laravel::testing::prelude::*;
use laravel_lighthouse::schema::Value;
use laravel_lighthouse::{Error, Lighthouse, LighthouseConfig, LighthouseServiceProvider, ScalarCodec};
use serde_json::{Value as Json, json};

#[laravel::test]
async fn provider_singles_and_three_item_batch_keep_exact_safe_errors_and_clean_reuse() {
    let parses = Arc::new(AtomicUsize::new(0));
    let serializes = Arc::new(AtomicUsize::new(0));
    let parse_count = parses.clone();
    let serialize_count = serializes.clone();
    let provider = LighthouseServiceProvider::new(
        Lighthouse::new()
            .schema_sdl(
                r#"
        scalar Encoded
        type Query {
            value(input:Encoded = "in:7"):Encoded @field(resolver:"Value")
            bad:[Encoded] @field(resolver:"Bad")
            sibling:Int! @field(resolver:"Sibling")
        }
    "#,
            )
            .scalar_codec(
                "Encoded",
                ScalarCodec::new(
                    move |wire| {
                        parse_count.fetch_add(1, Ordering::SeqCst);
                        match wire {
                            Value::String(text) => text
                                .strip_prefix("in:")
                                .and_then(|text| text.parse::<i64>().ok())
                                .map(Json::from)
                                .ok_or_else(|| {
                                    Error::validation(
                                        [("input".into(), vec!["Expected in:integer".into()])]
                                            .into_iter()
                                            .collect(),
                                    )
                                }),
                            _ => Err(Error::validation(
                                [("input".into(), vec!["Expected in:integer".into()])]
                                    .into_iter()
                                    .collect(),
                            )),
                        }
                    },
                    move |domain| {
                        serialize_count.fetch_add(1, Ordering::SeqCst);
                        domain
                            .as_i64()
                            .map(|value| Value::String(format!("out:{value}")))
                            .ok_or_else(|| Error::internal("private_scalar_domain_marker"))
                    },
                ),
            )
            .resolver("Value", |info| async move { Ok(info.args["input"].clone()) })
            .resolver("Bad", |_| async { Ok(json!([7, "private_scalar_domain_marker", 9])) })
            .resolver("Sibling", |_| async { Ok(json!(1)) }),
    );
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_DEBUG", "false"),
            ("LIGHTHOUSE_DEBUG", "false"),
            ("LIGHTHOUSE_ROUTE_URI", "/graphql"),
            ("LIGHTHOUSE_ROUTE_ENABLED", "true"),
            ("LIGHTHOUSE_ROUTE_GROUP", "none"),
            ("LIGHTHOUSE_VALIDATE_ON_BOOT", "false"),
            ("LIGHTHOUSE_SECURITY_MAX_QUERY_COMPLEXITY", "0"),
            ("LIGHTHOUSE_SECURITY_MAX_QUERY_DEPTH", "0"),
            ("CACHE_STORE", "memory"),
            ("SESSION_DRIVER", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("BROADCAST_CONNECTION", "discard"),
            ("WORKFLOW_STORE", "memory"),
            ("FEATURE_STORE", "memory"),
            ("OTEL_SDK_DISABLED", "true"),
        ])
        .with_config(|config, _| {
            config.database.default = "scalar_codec".into();
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.add_connection("scalar_codec", connection);
            let lighthouse = config.section_mut::<LighthouseConfig>();
            lighthouse.route_uri = "/graphql".into();
            lighthouse.route_enabled = true;
            lighthouse.route_group = "none".into();
            lighthouse.debug = Some(false);
            lighthouse.max_query_complexity = 0;
            lighthouse.max_query_depth = 0;
            lighthouse.validate_on_boot = false;
        })
        .with_providers(move |providers| {
            providers.add(provider);
        })
        .create();
    for body in [
        json!({"query":"{ value }"}),
        json!({"query":r#"{ value(input:"in:0007") }"#}),
        json!({"query":"query($v:Encoded){value(input:$v)}","variables":{"v":"in:7"}}),
        json!({"query":r#"query($v:Encoded = "in:7"){value(input:$v)}"#}),
    ] {
        let response = app.post("/graphql").json(body).await;
        response.assert_ok();
        let body = response.json();
        assert_eq!(body["data"], json!({"value":"out:7"}));
        assert!(body.get("errors").is_none(), "{body}");
    }
    let omitted = app
        .post("/graphql")
        .json(json!({"query":"query($v:Encoded){value(input:$v)}"}))
        .await;
    assert_eq!(omitted.json(), json!({"data":{"value":null}}));
    assert_eq!(parses.load(Ordering::SeqCst), 4);
    assert_eq!(serializes.load(Ordering::SeqCst), 4);
    let response = app
        .post("/graphql")
        .json(json!([
            {"query":"{ alias:value(input:7) sibling }"},
            {"query":"{ alias:bad sibling }"},
            {"query":"{ value }"}
        ]))
        .await;
    response.assert_ok();
    let body = response.json();
    assert_eq!(body.as_array().unwrap().len(), 3);
    assert_eq!(body[0]["data"], json!({"alias":null,"sibling":1}));
    assert_eq!(body[0]["errors"].as_array().unwrap().len(), 1);
    assert_eq!(body[0]["errors"][0]["path"], json!(["alias"]));
    assert_eq!(
        body[0]["errors"][0]["message"],
        "Validation failed for the field [alias]."
    );
    assert_eq!(body[0]["errors"][0]["locations"], json!([{"line":1,"column":3}]));
    assert_eq!(
        body[0]["errors"][0]["extensions"],
        json!({"validation":{"input":["Expected in:integer"]}})
    );
    assert_eq!(body[1]["data"], json!({"alias":["out:7",null,"out:9"],"sibling":1}));
    assert_eq!(body[1]["errors"].as_array().unwrap().len(), 1);
    assert_eq!(body[1]["errors"][0]["path"], json!(["alias", 1]));
    assert_eq!(body[1]["errors"][0]["locations"], json!([{"line":1,"column":3}]));
    assert_eq!(body[1]["errors"][0]["message"], "Internal server error");
    assert!(body[1]["errors"][0].get("extensions").is_none());
    assert!(!body.to_string().contains("private_scalar_domain_marker"));
    assert_eq!(body[2], json!({"data":{"value":"out:7"}}));
    assert_eq!(parses.load(Ordering::SeqCst), 6);
    assert_eq!(serializes.load(Ordering::SeqCst), 8);
    let response = app.post("/graphql").json(json!({"query":"{ value }"})).await;
    response.assert_ok();
    let body = response.json();
    assert_eq!(body["data"], json!({"value":"out:7"}));
    assert!(body.get("errors").is_none(), "{body}");
    assert_eq!(parses.load(Ordering::SeqCst), 7);
    assert_eq!(serializes.load(Ordering::SeqCst), 9);
}

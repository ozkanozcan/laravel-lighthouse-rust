//! Current public-API subscription admission contracts, not delivery support.

use laravel_lighthouse::{DirectiveExtension, GraphQL, Lighthouse, SchemaError};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const UNSUPPORTED_ROOT: &str = "Subscriptions are not supported by laravel-lighthouse yet.";

fn assert_definition_error(lighthouse: Lighthouse, expected: &str) {
    let error = GraphQL::build(lighthouse).expect_err("schema admission must fail");
    assert!(matches!(&error, SchemaError::Definition(_)), "{error:?}");
    assert_eq!(error.to_string(), expected);
}

fn assert_reserved_registration(extension: DirectiveExtension, name: &str, override_builtin: bool) {
    let expected = if override_builtin {
        "Only the @field resolver supports builtin replacement.".to_owned()
    } else {
        format!("@{name} requires an explicit builtin override.")
    };
    let extension = if override_builtin {
        extension.override_builtin()
    } else {
        extension
    };
    assert_definition_error(
        Lighthouse::new()
            .schema_sdl("type Query { ready: Boolean }")
            .directive(extension),
        &expected,
    );
}

#[test]
fn subscription_root_is_rejected_without_annotations() {
    assert_definition_error(
        Lighthouse::new().schema_sdl("type Query { ready: Boolean } type Subscription { changed: String }"),
        UNSUPPORTED_ROOT,
    );
}

#[test]
fn merged_subscription_extension_is_rejected() {
    assert_definition_error(
        Lighthouse::new().schema_sdl(
            r#"
            type Query { ready: Boolean }
            type Subscription { original: String }
            extend type Subscription { changed: String }
            "#,
        ),
        UNSUPPORTED_ROOT,
    );
}

#[test]
fn guard_and_client_injection_do_not_enable_subscriptions() {
    assert_definition_error(
        Lighthouse::new().schema_sdl(
            r#"
            type Query { ready: Boolean }
            type Subscription { original: String }
            extend type Subscription @guard {
                changed(config_client_id: ID): String
                    @inject(context: "client.id", name: "config_client_id")
            }
            "#,
        ),
        UNSUPPORTED_ROOT,
    );
}

#[test]
fn inert_subscription_declaration_does_not_enable_the_root() {
    assert_definition_error(
        Lighthouse::new().schema_sdl(
            r#"
            directive @subscription(class: String) on FIELD_DEFINITION
            type Query { ready: Boolean }
            type Subscription { changed: String @subscription(class: "ExplicitChanged") }
            "#,
        ),
        UNSUPPORTED_ROOT,
    );
}

#[test]
fn ordinary_resolver_registration_does_not_enable_the_subscription_root() {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    assert_definition_error(
        Lighthouse::new()
            .schema_sdl(
                r#"
                type Query { ready: Boolean }
                type Subscription { changed: String @field(resolver: "Changed") }
                "#,
            )
            .resolver("Changed", move |_| {
                observed.fetch_add(1, Ordering::SeqCst);
                async { Ok(json!("changed")) }
            }),
        UNSUPPORTED_ROOT,
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn implicit_subscription_annotation_is_rejected_before_root_planning() {
    assert_definition_error(
        Lighthouse::new().schema_sdl(
            r#"
            type Query { ready: Boolean }
            type Subscription { changed: String @subscription }
            "#,
        ),
        "The Lighthouse directive @subscription on [Subscription.changed] is not supported by laravel-lighthouse yet.",
    );
}

#[test]
fn explicit_subscription_class_is_rejected_before_root_planning() {
    assert_definition_error(
        Lighthouse::new().schema_sdl(
            r#"
            type Query { ready: Boolean }
            type Subscription { changed: String @subscription(class: "ExplicitChanged") }
            "#,
        ),
        "The Lighthouse directive @subscription on [Subscription.changed] is not supported by laravel-lighthouse yet.",
    );
}

#[test]
fn broadcast_queue_choice_does_not_bypass_unsupported_directive_admission() {
    for should_queue in [false, true] {
        assert_definition_error(
            Lighthouse::new().schema_sdl(format!(
                r#"
                type Query {{ ready: Boolean }}
                type Mutation {{
                    publish: Boolean @broadcast(subscription: "changed", shouldQueue: {should_queue})
                }}
                "#,
            )),
            "The Lighthouse directive @broadcast on [Mutation.publish] is not supported by laravel-lighthouse yet.",
        );
    }
}

#[test]
fn reserved_subscription_metadata_cannot_be_registered_or_overridden() {
    for name in ["subscription", "broadcast"] {
        for override_builtin in [false, true] {
            assert_reserved_registration(
                DirectiveExtension::metadata(format!("directive @{name} on FIELD_DEFINITION")),
                name,
                override_builtin,
            );
        }
    }
}

#[test]
fn reserved_subscription_resolvers_are_rejected_without_invoking_callbacks() {
    for name in ["subscription", "broadcast"] {
        for override_builtin in [false, true] {
            let calls = Arc::new(AtomicUsize::new(0));
            let observed = Arc::clone(&calls);
            assert_reserved_registration(
                DirectiveExtension::resolver(format!("directive @{name} on FIELD_DEFINITION"), move |_, _| {
                    observed.fetch_add(1, Ordering::SeqCst);
                    async { Ok(json!(true)) }
                }),
                name,
                override_builtin,
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        }
    }
}

#[test]
fn reserved_subscription_middleware_is_rejected_without_invoking_callbacks() {
    for name in ["subscription", "broadcast"] {
        for override_builtin in [false, true] {
            let calls = Arc::new(AtomicUsize::new(0));
            let observed = Arc::clone(&calls);
            assert_reserved_registration(
                DirectiveExtension::middleware(
                    format!("directive @{name} on FIELD_DEFINITION"),
                    move |_, info, next| {
                        observed.fetch_add(1, Ordering::SeqCst);
                        next.run(info)
                    },
                ),
                name,
                override_builtin,
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        }
    }
}

#[test]
fn declared_broadcast_still_builds_without_directive_registrations() {
    for global in [false, true] {
        for hook in [false, true] {
            let calls = Arc::new(AtomicUsize::new(0));
            let observed = Arc::clone(&calls);
            let mut lighthouse = Lighthouse::new()
                .schema_sdl(
                    r#"
                    directive @broadcast(subscription: String!, shouldQueue: Boolean) on FIELD_DEFINITION
                    type Query { ready: Boolean }
                    type Mutation {
                        publish: Boolean @field(resolver: "Publish")
                            @broadcast(subscription: "changed", shouldQueue: true)
                    }
                    "#,
                )
                .resolver("Publish", |_| async { Ok(json!(true)) });
            if global {
                lighthouse = lighthouse.field_middleware(move |info, next| {
                    observed.fetch_add(1, Ordering::SeqCst);
                    next.run(info)
                });
            }
            if hook {
                lighthouse = lighthouse.manipulate_ast(|_| Ok(()));
            }
            let graphql = GraphQL::build(lighthouse)
                .expect("legacy declared metadata must not be mistaken for executable broadcast support");
            assert!(!graphql.sdl().contains("type Subscription"));
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        }
    }
}

#[test]
fn registered_marker_enables_strict_rejection_of_unregistered_broadcast() {
    assert_definition_error(
        Lighthouse::new()
            .schema_sdl(
                r#"
                directive @broadcast(subscription: String!, shouldQueue: Boolean) on FIELD_DEFINITION
                type Query { ready: Boolean }
                type Mutation {
                    publish: Boolean @broadcast(subscription: "changed", shouldQueue: true)
                }
                "#,
            )
            .directive(DirectiveExtension::metadata("directive @marker on OBJECT")),
        "The Lighthouse directive @broadcast on [Mutation.publish] is not supported by laravel-lighthouse yet.",
    );
}

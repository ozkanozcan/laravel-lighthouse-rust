use ::laravel::console::{Console, command};
use ::laravel::foundation::Application;

use super::server::LighthouseServer;
use crate::datasource::Context;

/// The introspection query `--json` runs.
const INTROSPECTION: &str = r"
query IntrospectionQuery {
  __schema {
    queryType { name }
    mutationType { name }
    subscriptionType { name }
    types { ...FullType }
    directives { name description locations args { ...InputValue } }
  }
}
fragment FullType on __Type {
  kind name description
  fields(includeDeprecated: true) {
    name description args { ...InputValue } type { ...TypeRef } isDeprecated deprecationReason
  }
  inputFields { ...InputValue }
  interfaces { ...TypeRef }
  enumValues(includeDeprecated: true) { name description isDeprecated deprecationReason }
  possibleTypes { ...TypeRef }
}
fragment InputValue on __InputValue { name description type { ...TypeRef } defaultValue }
fragment TypeRef on __Type {
  kind name
  ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name } } } } } } }
}
";

/// Compile the GraphQL schema and print the result.
#[command("lighthouse:print-schema")]
pub async fn print_schema(
    /// Write the output to `storage/app/lighthouse-schema.graphql` (or `.json`) instead of printing it.
    #[arg(long, short = 'W')]
    write: bool,
    /// Output the introspection result as JSON instead of SDL.
    #[arg(long)]
    json: bool,
    /// Sort fields, arguments and enum values alphabetically.
    #[arg(long)]
    sort: bool,
    console: &mut Console,
    app: &Application,
) -> u8 {
    let server = match ::laravel::resolve::<LighthouseServer>().await {
        Ok(server) => server,
        Err(error) => {
            console.error(error.to_string());
            return 1;
        }
    };

    let (output, extension) = if json {
        if sort {
            console.error("--sort option is not supported with --json");
            return 1;
        }

        let context = Context::new(std::sync::Arc::clone(&server.source));
        let result = server.execute(crate::Request::new(INTROSPECTION), context).await;
        (serde_json::to_string_pretty(&result).unwrap_or_default(), "json")
    } else if sort {
        (server.schema().sdl_sorted(), "graphql")
    } else {
        (server.schema().sdl(), "graphql")
    };

    if write {
        let path = app
            .config()
            .app
            .storage_path(format!("app/lighthouse-schema.{extension}"));
        if let Some(parent) = path.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            console.error(format!("Could not create {}: {error}", parent.display()));
            return 1;
        }

        if let Err(error) = std::fs::write(&path, output) {
            console.error(format!("Could not write {}: {error}", path.display()));
            return 1;
        }

        console.info(format!("Wrote schema to {}.", path.display()));
    } else {
        console.line(output);
    }

    0
}

/// Validate the GraphQL schema definition.
#[command("lighthouse:validate-schema")]
pub async fn validate_schema(console: &mut Console) -> u8 {
    match ::laravel::resolve::<LighthouseServer>().await {
        Ok(_) => {
            console.info("The defined schema is valid.");
            0
        }
        Err(error) => {
            console.error(error.to_string());
            1
        }
    }
}

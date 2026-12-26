use std::sync::Arc;

use ::laravel::container::Inject;
use ::laravel::http::{Json, Method, Request, Response, UploadedFile};
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::Value;

use super::source::LaravelSource;
use crate::datasource::{AuthUser, Context, DataSource, InjectionValues};
use crate::execution::GraphQL;

/// Reads the signed-in user of a request.
pub(crate) type UserResolver = for<'a> fn(&'a mut Request) -> BoxFuture<'a, ::laravel::Result<Option<AuthUser>>>;

/// The built schema and its data source, as a container singleton. Resolve it with `Inject<LighthouseServer>`.
#[derive(Clone)]
pub struct LighthouseServer {
    pub(crate) graphql: GraphQL,
    pub(crate) source: Arc<dyn DataSource>,
    pub(crate) user: Option<UserResolver>,
    prepared: Arc<std::sync::atomic::AtomicBool>,
}

impl std::fmt::Debug for LighthouseServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LighthouseServer").finish_non_exhaustive()
    }
}

impl LighthouseServer {
    pub(crate) fn new(graphql: GraphQL, source: LaravelSource, user: Option<UserResolver>) -> Self {
        Self {
            graphql,
            source: Arc::new(source),
            user,
            prepared: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// The executable schema.
    #[must_use]
    pub fn schema(&self) -> &GraphQL {
        &self.graphql
    }

    /// The request context: the data source, signed-in user, IP and frozen injection values.
    ///
    /// Trusted middleware or authentication may insert [`InjectionValues`] into the request extensions.
    /// They are captured after authentication, once for the HTTP request, including every operation in a batch.
    /// Client JSON extensions are not a source of trusted values.
    ///
    /// # Errors
    ///
    /// When reading the user fails.
    pub async fn context(&self, request: &mut Request) -> ::laravel::Result<Context> {
        // Learn the tables (timestamps, soft deletes) once, before any mutation opens a transaction.
        if !self.prepared.load(std::sync::atomic::Ordering::Acquire) {
            self.source
                .prepare(self.graphql.tables())
                .await
                .map_err(|error| ::laravel::Error::msg(error.to_string()))?;
            self.prepared.store(true, std::sync::atomic::Ordering::Release);
        }

        let user = match self.user {
            Some(resolve) => resolve(request).await?,
            None => None,
        };

        let mut context = Context::new(Arc::clone(&self.source))
            .with_spawner(Arc::new(|future| {
                ::laravel::task::spawn(future);
            }))
            .with_user(user)
            .with_ip(request.ip().to_string());
        // A transaction belongs to its current task. Check at execution time, since the
        // caller can open one after constructing the context.
        context.can_spawn = || matches!(::laravel::db::in_transaction(), Ok(false));
        // The context is new, so nothing is attached yet and `with_injection_values` could not fail here.
        context.injection_values = request.extension::<InjectionValues>().cloned();
        Ok(context)
    }

    /// Run a GraphQL request in the application's context, outside HTTP, such as from a job or a command.
    pub async fn execute(&self, request: impl Into<crate::Request>, context: Context) -> Value {
        self.graphql.execute_json(request, context).await
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Operation {
    #[serde(default)]
    query: String,
    #[serde(default)]
    variables: Option<Value>,
    #[serde(default)]
    operation_name: Option<String>,
    #[serde(default)]
    extensions: Option<Value>,
}

impl Operation {
    fn into_request(self) -> crate::Request {
        let mut request = crate::Request::new(self.query);

        if let Some(Value::Object(variables)) = self.variables {
            request = request.variables(variables.into());
        }
        if let Some(name) = self.operation_name.filter(|name| !name.is_empty()) {
            request = request.operation_name(name);
        }
        let _ = self.extensions;

        request
    }
}

#[derive(Debug, Deserialize)]
struct QueryParams {
    #[serde(default)]
    query: String,
    #[serde(default)]
    variables: Option<String>,
    #[serde(default, rename = "operationName")]
    operation_name: Option<String>,
}

fn error_body(message: &str) -> Value {
    serde_json::json!({ "errors": [{ "message": message, "extensions": { "category": "request" } }] })
}

/// The files of a GraphQL multipart request (the `operations` and `map` fields and up to 20 files named `0` to
/// `19`), as the multipart request specification and Lighthouse's `Upload` scalar use them.
#[::laravel::input]
#[validate(anyone)]
struct Multipart {
    operations: String,
    map: Option<String>,
    #[serde(rename = "0")]
    f0: Option<UploadedFile>,
    #[serde(rename = "1")]
    f1: Option<UploadedFile>,
    #[serde(rename = "2")]
    f2: Option<UploadedFile>,
    #[serde(rename = "3")]
    f3: Option<UploadedFile>,
    #[serde(rename = "4")]
    f4: Option<UploadedFile>,
    #[serde(rename = "5")]
    f5: Option<UploadedFile>,
    #[serde(rename = "6")]
    f6: Option<UploadedFile>,
    #[serde(rename = "7")]
    f7: Option<UploadedFile>,
    #[serde(rename = "8")]
    f8: Option<UploadedFile>,
    #[serde(rename = "9")]
    f9: Option<UploadedFile>,
}

impl Multipart {
    fn files(self) -> Vec<(String, UploadedFile)> {
        [
            self.f0, self.f1, self.f2, self.f3, self.f4, self.f5, self.f6, self.f7, self.f8, self.f9,
        ]
        .into_iter()
        .enumerate()
        .filter_map(|(index, file)| file.map(|file| (index.to_string(), file)))
        .collect()
    }
}

/// The value at a dotted path such as `variables.file` or `variables.files.0`.
fn path_mut<'a>(value: &'a mut Value, path: &str) -> Option<&'a mut Value> {
    path.split('.').try_fold(value, |current, segment| match current {
        Value::Object(object) => object.get_mut(segment),
        Value::Array(items) => segment
            .parse::<usize>()
            .ok()
            .and_then(|position| items.get_mut(position)),
        _ => None,
    })
}

/// Put upload placeholders into the operations where the map says the files go.
fn place_uploads(operations: &mut Value, map: &serde_json::Map<String, Value>, names: &[String]) {
    for (index, name) in names.iter().enumerate() {
        let Some(paths) = map.get(name).and_then(Value::as_array) else {
            continue;
        };
        for path in paths.iter().filter_map(Value::as_str) {
            if let Some(target) = path_mut(operations, path) {
                *target = serde_json::json!({ crate::execution_upload_key(): index });
            }
        }
    }
}

fn respond(server: &LighthouseServer, body: Value, query: Option<(&str, Option<&str>)>) -> Response {
    let mut response = Response::new(Json(body));

    if let Some((query, operation)) = query
        && server.graphql.uses_cache_control()
        && let Some(value) = server.graphql.cache_control(query, operation)
        && let Ok(value) = ::laravel::http::HeaderValue::from_str(&value)
    {
        response
            .headers_mut()
            .insert(::laravel::http::header::CACHE_CONTROL, value);
    }

    response
}

/// The GraphQL endpoint: `POST` with a JSON body (one operation or a batch array) or a multipart body with
/// uploads, or `GET` with `query`, `variables` and `operationName` in the query string.
///
/// The provider registers it at `LIGHTHOUSE_ROUTE_URI`. To mount it yourself, set `LIGHTHOUSE_ROUTE_ENABLED=false`
/// and add it to your routes, such as `route.post("/graphql", laravel_lighthouse::graphql)`.
///
/// # Errors
///
/// When the body cannot be read or the user cannot be loaded. GraphQL errors are part of a `200` response, as in
/// Lighthouse.
pub async fn graphql(server: Inject<LighthouseServer>, mut request: Request) -> ::laravel::Result<Response> {
    let mut context = server.context(&mut request).await?;

    if *request.method() == Method::GET {
        let query = request.uri().query().unwrap_or_default();
        let params: QueryParams = match serde_urlencoded::from_str(query) {
            Ok(params) => params,
            Err(_) => {
                return Ok(respond(
                    &server,
                    error_body("The query string could not be read."),
                    None,
                ));
            }
        };
        let variables = match params.variables.as_deref().map(serde_json::from_str::<Value>) {
            Some(Ok(variables)) => Some(variables),
            Some(Err(_)) => return Ok(respond(&server, error_body("The variables are not valid JSON."), None)),
            None => None,
        };
        let query_text = params.query.clone();
        let operation_name = params.operation_name.clone();
        let operation = Operation {
            query: params.query,
            variables,
            operation_name: params.operation_name,
            extensions: None,
        };

        let body = server.execute(operation.into_request(), context).await;
        return Ok(respond(&server, body, Some((&query_text, operation_name.as_deref()))));
    }

    request.load_input().await?;

    let payload = if request.content().is_none() {
        // A multipart body: the GraphQL multipart request specification.
        let Ok(multipart) = request.validate::<Multipart>().await else {
            return Ok(respond(
                &server,
                error_body("The multipart request could not be read."),
                None,
            ));
        };
        let Ok(mut operations) = serde_json::from_str::<Value>(&multipart.operations) else {
            return Ok(respond(&server, error_body("The operations field must be JSON."), None));
        };
        let map: serde_json::Map<String, Value> = multipart
            .map
            .as_deref()
            .and_then(|map| serde_json::from_str(map).ok())
            .unwrap_or_default();
        let files = multipart.files();
        let names: Vec<String> = files.iter().map(|(name, _)| name.clone()).collect();
        place_uploads(&mut operations, &map, &names);
        context = context.with_uploads(
            files
                .into_iter()
                .map(|(_, file)| Arc::new(file) as Arc<dyn std::any::Any + Send + Sync>)
                .collect(),
        );
        operations
    } else {
        let body = request.content().map(|bytes| bytes.to_vec()).unwrap_or_default();
        let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
            return Ok(respond(
                &server,
                error_body("The request body must be a JSON GraphQL operation."),
                None,
            ));
        };
        payload
    };

    match payload {
        Value::Array(operations) => {
            let mut responses = Vec::with_capacity(operations.len());
            for operation in operations {
                responses.push(match serde_json::from_value::<Operation>(operation) {
                    Ok(operation) => server.execute(operation.into_request(), context.clone()).await,
                    Err(_) => error_body("The batched operation is not a GraphQL operation."),
                });
            }
            Ok(respond(&server, Value::Array(responses), None))
        }
        other => match serde_json::from_value::<Operation>(other) {
            Ok(operation) => {
                let query_text = operation.query.clone();
                let operation_name = operation.operation_name.clone();
                let body = server.execute(operation.into_request(), context).await;
                Ok(respond(&server, body, Some((&query_text, operation_name.as_deref()))))
            }
            Err(_) => Ok(respond(
                &server,
                error_body("The request body must be a JSON GraphQL operation."),
                None,
            )),
        },
    }
}

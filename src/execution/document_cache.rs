//! Opt-in, process-local executable-document reuse. No response or auth caching.
use std::collections::{VecDeque, hash_map::RandomState};
use std::hash::BuildHasher;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use async_graphql::extensions::{
    Extension, ExtensionContext, ExtensionFactory, NextParseQuery, NextValidation, NextValidationStructure,
};
use async_graphql::parser::types::ExecutableDocument;
use async_graphql::{
    Request, ServerError, ValidationCache, ValidationCacheEntry, ValidationCacheStorage, ValidationResult, Variables,
};
use futures_util::future::BoxFuture;

/// Independent controls. Parsed caching defaults on; structural validation
/// reuse is opt-in. Both may be explicitly disabled without storage I/O.
/// Entries are process/parser-version-local. Equivalent schema builds can reuse
/// proofs through the same injected store/namespace; engine registry and rule
/// identity checks remain authoritative, never SDL or a selector hash alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentCacheConfig {
    /// Cache parsed source automatically in execution and explicit preparation.
    pub query_enabled: bool,
    /// Reuse only engine-issued structural validation proofs on execution.
    pub validation_enabled: bool,
    /// Maximum entries in the built-in memory store (both entry kinds combined).
    pub capacity: usize,
    /// Maximum UTF-8 source bytes admitted per document. AST admission also
    /// requires its bounded version-local JSON representation to fit 16 times
    /// this budget. Larger documents execute/validate normally without retention.
    /// These are logical admission bounds, not allocator/RSS or request-size limits.
    pub max_document_bytes: usize,
    /// Expiry in seconds. Zero disables retention, not request execution.
    pub ttl_seconds: u64,
    /// Application-controlled invalidation namespace; do not put secrets here.
    pub namespace: String,
    /// Registered storage name, or `memory` for the bounded built-in store.
    pub store: String,
}
impl Default for DocumentCacheConfig {
    fn default() -> Self {
        Self {
            query_enabled: true,
            validation_enabled: false,
            capacity: 256,
            max_document_bytes: 65536,
            ttl_seconds: 300,
            namespace: String::new(),
            store: "memory".into(),
        }
    }
}

/// Work counters, not latency measurements. Clones share these counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DocumentCacheStats {
    /// Actual source parser invocations owned by this package, including header
    /// analysis. Engine-owned parsing while caching is disabled is not included.
    pub parse_calls: usize,
    /// Actual cold structural validations with validation caching enabled,
    /// including full validation when a document is not admitted.
    pub structural_validation_calls: usize,
    /// Storage failures treated as cold misses (never validation success).
    pub storage_errors: usize,
}

#[derive(Clone)]
enum Cached {
    Parsed(Arc<ExecutableDocument>),
    Validated(ValidationCacheEntry),
}

/// Opaque, cloneable, process/parser-version-local cache payload. No stable
/// serialization format is promised. Private exact-source identity prevents
/// foreign payloads or selector collisions from becoming document authority.
#[derive(Clone)]
pub struct DocumentCacheEntry {
    key: String,
    source: Arc<str>,
    value: Cached,
}

/// Async storage boundary. Bound capacity and honor TTL; never log source keys.
/// Return errors for outages: callers execute cold and count the failure.
/// Futures may borrow the store, must be Send, and must not block an executor.
pub trait DocumentCacheStorage: Send + Sync + 'static {
    /// Retrieve a process-local payload, or None on a miss.
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, crate::Result<Option<DocumentCacheEntry>>>;
    /// Store the payload for at most ttl. Partial writes on error are permitted;
    /// identity is verified on retrieval. Cancellation drops this future only.
    fn insert<'a>(&'a self, key: String, entry: DocumentCacheEntry, ttl: Duration) -> BoxFuture<'a, crate::Result<()>>;
}

struct MemoryEntry {
    key: String,
    inserted: Duration,
    ttl: Duration,
    value: DocumentCacheEntry,
}
/// Bounded FIFO store shared by any schema clones that own it. Entries never
/// cross processes or parser releases; expired entries are pruned on access.
/// No lock is held across awaits or caller callbacks. Poisoned locks recover
/// their existing entries; immutable payload identity is checked by the owner.
pub struct MemoryDocumentCache {
    capacity: usize,
    entries: Mutex<VecDeque<MemoryEntry>>,
    clock: Arc<dyn Fn() -> Duration + Send + Sync>,
}
impl MemoryDocumentCache {
    /// Allocate an empty store. Zero capacity retains nothing.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let epoch = Instant::now();
        Self::with_clock(capacity, move || epoch.elapsed())
    }
    /// Supply a monotonic elapsed-time clock, enabling deterministic expiry tests.
    /// The clock must not reenter this store or perform blocking work.
    #[must_use]
    pub fn with_clock(capacity: usize, clock: impl Fn() -> Duration + Send + Sync + 'static) -> Self {
        Self {
            capacity,
            entries: Mutex::new(VecDeque::new()),
            clock: Arc::new(clock),
        }
    }
}
impl DocumentCacheStorage for MemoryDocumentCache {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, crate::Result<Option<DocumentCacheEntry>>> {
        Box::pin(async move {
            let now = (self.clock)();
            let mut entries = self.entries.lock().unwrap_or_else(|error| error.into_inner());
            entries.retain(|entry| now.saturating_sub(entry.inserted) < entry.ttl);
            Ok(entries
                .iter()
                .find(|entry| entry.key == key)
                .map(|entry| entry.value.clone()))
        })
    }
    fn insert<'a>(&'a self, key: String, value: DocumentCacheEntry, ttl: Duration) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move {
            if self.capacity == 0 || ttl.is_zero() {
                return Ok(());
            }
            let now = (self.clock)();
            let mut entries = self.entries.lock().unwrap_or_else(|error| error.into_inner());
            entries.retain(|entry| entry.key != key && now.saturating_sub(entry.inserted) < entry.ttl);
            while entries.len() >= self.capacity {
                entries.pop_front();
            }
            entries.push_back(MemoryEntry {
                key,
                inserted: now,
                ttl,
                value,
            });
            Ok(())
        })
    }
}

pub(crate) struct DocumentCaches {
    config: DocumentCacheConfig,
    prefix: String,
    key_hasher: RandomState,
    store: Arc<dyn DocumentCacheStorage>,
    parses: AtomicUsize,
    structures: AtomicUsize,
    failures: AtomicUsize,
}
impl DocumentCaches {
    pub(crate) fn new(config: DocumentCacheConfig, store: Option<Arc<dyn DocumentCacheStorage>>) -> Arc<Self> {
        // One process-local keyed selector permits equivalent rebuilds to find
        // entries in the same injected store. Exact source and engine-owned
        // structural proof identity, not this selector, authorize reuse.
        static HASHER: std::sync::OnceLock<RandomState> = std::sync::OnceLock::new();
        let prefix = format!("lighthouse-document-v2:{}:", std::process::id());
        let store = store.unwrap_or_else(|| Arc::new(MemoryDocumentCache::new(config.capacity)));
        Arc::new(Self {
            config,
            prefix,
            key_hasher: HASHER.get_or_init(RandomState::new).clone(),
            store,
            parses: AtomicUsize::new(0),
            structures: AtomicUsize::new(0),
            failures: AtomicUsize::new(0),
        })
    }
    fn admits(&self, source: &str) -> bool {
        self.config.capacity > 0 && self.config.ttl_seconds > 0 && source.len() <= self.config.max_document_bytes
    }
    fn admits_document(&self, source: &str, document: &ExecutableDocument) -> bool {
        let budget = self.config.max_document_bytes.saturating_mul(16);
        // A failed bounded serialization means non-admission only; real engine
        // execution/validation still owns the document and its errors.
        self.admits(source) && serde_json::to_writer(AstBudget(budget), document).is_ok()
    }
    fn key(&self, kind: &str, source: &str) -> String {
        // A keyed selector hides literals from external-store key instrumentation.
        // Hashes are never authority: private payload source and engine proof
        // identity must also match, including on a selector collision.
        let selector = self.key_hasher.hash_one((&self.config.namespace, kind, source));
        format!("{}{kind}:{selector:016x}", self.prefix)
    }
    async fn get(&self, key: &str, source: &str) -> Option<Cached> {
        match self.store.get(key).await {
            Ok(Some(entry)) if entry.key == key && entry.source.as_ref() == source => Some(entry.value),
            Ok(_) => None,
            // Cache outages must never skip validation or prevent cold execution.
            // Count the failure without logging potentially sensitive store messages/keys.
            Err(_) => {
                self.failures.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }
    async fn insert(&self, key: String, source: &str, value: Cached) {
        let entry = DocumentCacheEntry {
            key: key.clone(),
            source: Arc::from(source),
            value,
        };
        if self
            .store
            .insert(key, entry, Duration::from_secs(self.config.ttl_seconds))
            .await
            .is_err()
        {
            self.failures.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub(crate) fn validation_enabled(&self) -> bool {
        self.config.validation_enabled
    }
    pub(crate) fn record_parse(&self) {
        self.parses.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn stats(&self) -> DocumentCacheStats {
        DocumentCacheStats {
            parse_calls: self.parses.load(Ordering::Relaxed),
            structural_validation_calls: self.structures.load(Ordering::Relaxed),
            storage_errors: self.failures.load(Ordering::Relaxed),
        }
    }
    pub(crate) async fn prepare(&self, request: &mut Request) -> Result<(), ServerError> {
        if self.config.query_enabled && !request.has_parsed_query() {
            request.set_parsed_query(self.document(&request.query).await?);
        }
        Ok(())
    }
    pub(crate) async fn request(&self, source: &str) -> Result<Request, ServerError> {
        let mut request = Request::new(source);
        request.set_parsed_query(self.document(source).await?);
        Ok(request)
    }
    async fn document(&self, source: &str) -> Result<ExecutableDocument, ServerError> {
        let cacheable = self.config.query_enabled && self.admits(source);
        let key = cacheable.then(|| self.key("parsed", source));
        let document = match &key {
            Some(key) => match self.get(key, source).await {
                Some(Cached::Parsed(document)) => Some(document),
                _ => None,
            },
            None => None,
        };
        let document = match document {
            Some(document) => (*document).clone(),
            None => {
                self.record_parse();
                let document = async_graphql::parser::parse_query(source)?;
                if let Some(key) = key
                    && self.admits_document(source, &document)
                {
                    self.insert(key, source, Cached::Parsed(Arc::new(document.clone())))
                        .await;
                }
                document
            }
        };
        Ok(document)
    }
}

pub(crate) struct CacheExtensionFactory(pub(crate) Arc<DocumentCaches>);
impl ExtensionFactory for CacheExtensionFactory {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(CacheExtension {
            shared: Arc::clone(&self.0),
            admitted: AtomicBool::new(false),
        })
    }
}
struct CacheExtension {
    shared: Arc<DocumentCaches>,
    admitted: AtomicBool,
}

// Count a version-local representation solely for admission, never identity or
// persistence. Abort at the budget without allocating a second AST/JSON buffer.
struct AstBudget(usize);
impl std::io::Write for AstBudget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.0 {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        self.0 -= bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Extension for CacheExtension {
    fn parse_query<'a, 'b, 'c, 'd, 'e, 'g, 'f>(
        &'a self,
        ctx: &'b ExtensionContext<'c>,
        query: &'d str,
        variables: &'e Variables,
        next: NextParseQuery<'g>,
    ) -> BoxFuture<'f, Result<ExecutableDocument, ServerError>>
    where
        'a: 'f,
        'b: 'f,
        'c: 'f,
        'd: 'f,
        'e: 'f,
        'g: 'f,
        Self: 'f,
    {
        Box::pin(async move {
            let document = next.run(ctx, query, variables).await?;
            let admitted = self.shared.admits_document(query, &document);
            self.admitted.store(admitted, Ordering::Relaxed);
            Ok(document)
        })
    }
    fn validation<'a, 'b, 'c, 'd, 'f>(
        &'a self,
        ctx: &'b ExtensionContext<'c>,
        next: NextValidation<'d>,
    ) -> BoxFuture<'f, Result<ValidationResult, Vec<ServerError>>>
    where
        'a: 'f,
        'b: 'f,
        'c: 'f,
        'd: 'f,
        Self: 'f,
    {
        Box::pin(async move {
            if !self.admitted.load(Ordering::Relaxed) {
                self.shared.structures.fetch_add(1, Ordering::Relaxed);
                return next.run(ctx).await;
            }
            // This package installs only its fixed structural counting hook.
            // User middleware, scalar predicates, cost and authorization callbacks
            // execute on the live path, not in validation_structure.
            let cache = ValidationCache::new(CacheStorage(Arc::clone(&self.shared)))
                .with_schema_identity(format!("lighthouse-structure-v1:{}", self.shared.config.namespace));
            next.run_with_cache(ctx, cache).await
        })
    }
    fn validation_structure<'a, 'b, 'c, 'd, 'f>(
        &'a self,
        ctx: &'b ExtensionContext<'c>,
        next: NextValidationStructure<'d>,
    ) -> BoxFuture<'f, Result<(), Vec<ServerError>>>
    where
        'a: 'f,
        'b: 'f,
        'c: 'f,
        'd: 'f,
        Self: 'f,
    {
        Box::pin(async move {
            self.shared.structures.fetch_add(1, Ordering::Relaxed);
            next.run(ctx).await
        })
    }
}
struct CacheStorage(Arc<DocumentCaches>);
impl ValidationCacheStorage for CacheStorage {
    fn get<'a, 'b, 'f>(&'a self, source: &'b str) -> BoxFuture<'f, Option<ValidationCacheEntry>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(async move {
            if !self.0.admits(source) {
                return None;
            }
            match self.0.get(&self.0.key("validated", source), source).await {
                Some(Cached::Validated(entry)) => Some(entry),
                _ => None,
            }
        })
    }
    fn insert<'a, 'f>(&'a self, source: String, entry: ValidationCacheEntry) -> BoxFuture<'f, ()>
    where
        'a: 'f,
        Self: 'f,
    {
        Box::pin(async move {
            if self.0.admits(&source) {
                self.0
                    .insert(self.0.key("validated", &source), &source, Cached::Validated(entry))
                    .await;
            }
        })
    }
}

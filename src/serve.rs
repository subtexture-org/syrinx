//! Syrinx HTTP surface — one endpoint, N souls, you name the soul.
//!
//! "Speaks the same as git-lex": per-soul SPARQL is the IDENTICAL surface as
//! `git-lex-serve query`'s `/sparql`, just addressed by storage_id —
//! `/souls/{storage_id}/sparql`. A caller's query text works unchanged
//! against either server; the connection string is the only difference.
//!
//! Boundary-identity rule (non-negotiable, the old Door's graveyard):
//! identity crossing this network boundary is VALIDATED, never trusted, and
//! there is NO home/default soul — a malformed storage_id is 400, an unknown
//! one is 404, and no request ever routes anywhere it didn't explicitly name.

use axum::extract::{Path as AxPath, Query as AxQuery};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use git_lex::{open_store_read_only_at, w3c_query_at, W3cQueryError, W3cQueryOutcome};
use std::collections::HashMap;
use utoipa::{OpenApi, ToSchema};
use utoipa_swagger_ui::SwaggerUi;

use crate::registry::{self, ResolveError, Soul};

#[derive(serde::Serialize, ToSchema)]
pub struct HealthResponse {
    pub ok: bool,
    /// Number of routable souls in the machine registry right now.
    pub souls: usize,
    pub version: String,
}

#[derive(serde::Serialize, ToSchema)]
pub struct SoulEntry {
    pub storage_id: String,
    pub root: String,
}

#[derive(serde::Deserialize, ToSchema)]
pub struct QueryBody {
    /// SPARQL text (SPARQL 1.2 via oxigraph rdf-12). The routed soul's own
    /// prefixes (standard + its installed kit) are pre-declared.
    pub query: String,
}

#[derive(serde::Serialize, ToSchema)]
pub struct ErrorBody {
    pub error: String,
}

fn err(status: StatusCode, msg: String) -> Response {
    (status, Json(ErrorBody { error: msg })).into_response()
}

fn resolve_or_respond(storage_id: &str) -> Result<Soul, Response> {
    match registry::resolve(storage_id) {
        Ok(s) => Ok(s),
        Err(ResolveError::Malformed) => Err(err(
            StatusCode::BAD_REQUEST,
            format!("malformed storage_id {storage_id:?}: expected the soul's 40-hex genesis SHA"),
        )),
        Err(ResolveError::Unknown) => Err(err(
            StatusCode::NOT_FOUND,
            format!("unknown storage_id {storage_id}: not a soul in this machine's registry (~/.lex/repos)"),
        )),
    }
}

/// Route a query to ONE soul: open ITS store read-only, run with ITS
/// prefixes, relay the result. Runs "there" — nothing is merged, nothing
/// falls back.
fn run(storage_id: &str, query: &str) -> Response {
    let soul = match resolve_or_respond(storage_id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let Some(store) = open_store_read_only_at(&soul.root) else {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "soul {} has no synced store — run `git lex sync` in {}",
                soul.storage_id,
                soul.root.display()
            ),
        );
    };
    match w3c_query_at(Some(&soul.root), &store, query) {
        Ok(W3cQueryOutcome::Solutions(v)) | Ok(W3cQueryOutcome::Boolean(v)) => (
            [(header::CONTENT_TYPE, "application/sparql-results+json")],
            v.to_string(),
        )
            .into_response(),
        Ok(W3cQueryOutcome::Graph(nt)) => {
            ([(header::CONTENT_TYPE, "application/n-triples")], nt).into_response()
        }
        Err(W3cQueryError::Parse(e)) => err(StatusCode::BAD_REQUEST, format!("SPARQL parse error: {e}")),
        Err(W3cQueryError::Eval(e)) => {
            err(StatusCode::INTERNAL_SERVER_ERROR, format!("SPARQL evaluation error: {e}"))
        }
    }
}

#[utoipa::path(get, path = "/souls", tag = "souls",
    responses((status = 200, body = [SoulEntry])))]
async fn souls() -> Json<Vec<SoulEntry>> {
    Json(
        registry::scan()
            .into_values()
            .map(|s| SoulEntry {
                storage_id: s.storage_id,
                root: s.root.display().to_string(),
            })
            .collect(),
    )
}

#[utoipa::path(get, path = "/souls/{storage_id}/sparql", tag = "sparql",
    params(
        ("storage_id" = String, Path, description = "The soul's genesis SHA (40 hex)"),
        ("query" = String, Query, description = "SPARQL query text")),
    responses(
        (status = 200, description = "W3C application/sparql-results+json (SELECT/ASK) or application/n-triples (CONSTRUCT/DESCRIBE)"),
        (status = 400, body = ErrorBody, description = "Malformed storage_id or query"),
        (status = 404, body = ErrorBody, description = "Unknown storage_id — never a fallback"),
        (status = 503, body = ErrorBody, description = "Soul has no synced store")))]
async fn sparql_get(
    AxPath(storage_id): AxPath<String>,
    AxQuery(params): AxQuery<HashMap<String, String>>,
) -> Response {
    match params.get("query") {
        Some(q) => run(&storage_id, q),
        None => err(StatusCode::BAD_REQUEST, "missing ?query= parameter".to_string()),
    }
}

#[utoipa::path(post, path = "/souls/{storage_id}/sparql", tag = "sparql",
    params(("storage_id" = String, Path, description = "The soul's genesis SHA (40 hex)")),
    request_body(content = QueryBody,
        description = "application/sparql-query (raw), application/x-www-form-urlencoded (query=…), or application/json {\"query\": …}"),
    responses(
        (status = 200, description = "W3C application/sparql-results+json (SELECT/ASK) or application/n-triples (CONSTRUCT/DESCRIBE)"),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 503, body = ErrorBody)))]
async fn sparql_post(
    AxPath(storage_id): AxPath<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let text = String::from_utf8_lossy(&body).to_string();
    if ct.starts_with("application/sparql-query") {
        run(&storage_id, &text)
    } else if ct.starts_with("application/x-www-form-urlencoded") {
        match form_urlencoded::parse(body.as_ref()).find(|(k, _)| k == "query") {
            Some((_, q)) => run(&storage_id, &q),
            None => err(StatusCode::BAD_REQUEST, "missing query= form field".to_string()),
        }
    } else if ct.starts_with("application/json") {
        match serde_json::from_str::<QueryBody>(&text) {
            Ok(b) => run(&storage_id, &b.query),
            Err(e) => err(StatusCode::BAD_REQUEST, format!("invalid JSON body: {e}")),
        }
    } else {
        run(&storage_id, &text)
    }
}

#[utoipa::path(get, path = "/souls/{storage_id}/media", tag = "media",
    params(("storage_id" = String, Path)),
    responses((status = 501, body = ErrorBody, description = "Files lane is spec'd but not built — lands with Pan-in-git-lex mode")))]
async fn media_unimplemented(AxPath(storage_id): AxPath<String>) -> Response {
    // Validate identity FIRST even on the stub — the boundary rule holds on
    // every route from day one.
    if let Err(resp) = resolve_or_respond(&storage_id) {
        return resp;
    }
    err(
        StatusCode::NOT_IMPLEMENTED,
        "files lane not built yet: place/retrieve media lands with Pan-in-git-lex mode (Mode 2)".to_string(),
    )
}

#[utoipa::path(get, path = "/health", tag = "meta",
    responses((status = 200, body = HealthResponse)))]
async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        souls: registry::scan().len(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Syrinx",
        description = "One endpoint over many souls. Routes a request addressed to a storage_id (the soul's genesis SHA) to that ONE soul's git-lex store, runs it there, relays the result. A router, NOT a federator: nothing is merged, and there is never a default soul — malformed id = 400, unknown id = 404. Per-soul SPARQL speaks the identical surface as `git-lex-serve query` (SPARQL 1.2 via oxigraph rdf-12 over the standard protocol).",
    ),
    paths(souls, sparql_get, sparql_post, media_unimplemented, health),
    components(schemas(HealthResponse, SoulEntry, QueryBody, ErrorBody)),
    tags(
        (name = "souls", description = "Registry of routable souls"),
        (name = "sparql", description = "Per-soul SPARQL (identical surface to git-lex-serve query)"),
        (name = "media", description = "Per-soul file placement/retrieval (Mode-2 future)"),
        (name = "meta", description = "Router status")
    )
)]
pub struct ApiDoc;

pub fn router() -> Router {
    Router::new()
        .route("/souls", get(souls))
        .route("/souls/{storage_id}/sparql", get(sparql_get).post(sparql_post))
        .route("/souls/{storage_id}/media", get(media_unimplemented))
        .route("/health", get(health))
        .merge(SwaggerUi::new("/swagger-ui").url("/api-docs/openapi.json", ApiDoc::openapi()))
        .layer(tower_http::trace::TraceLayer::new_for_http())
}

/// Serve until ctrl-c.
pub async fn serve(bind: &str, port: u16) -> anyhow::Result<()> {
    let app = router();
    let addr = format!("{bind}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("syrinx routing on http://{addr} (swagger at /swagger-ui)");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("shutting down");
        })
        .await?;
    Ok(())
}

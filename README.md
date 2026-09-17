# Syrinx

> **One endpoint over many souls.** High-performance multi-agent query router for the [Subtexture](https://github.com/repolex-ai/subtexture) ecosystem.

Syrinx routes requests addressed to a specific `storage_id` (a soul's 40-character genesis commit SHA) to that **single soul's** underlying `git-lex` knowledge graph, evaluates the query in isolation, and relays the result.

It is strictly a **router, NOT a cross-soul federator**:
- Nothing is merged across souls.
- There is never a default or fallback soul.
- Every query executes exclusively within the context, store, and declared ontology prefixes of the targeted soul.

---

## Architectural Principles

### 1. The Boundary-Identity Rule
Identity crossing a network boundary is **strictly validated, never assumed**:
- A malformed `storage_id` (not a 40-character hex SHA) returns `400 Bad Request`.
- An unknown `storage_id` (not found in the local machine registry) returns `404 Not Found`.
- Requests never silently fall back to another soul or default store. Soul isolation is the fundamental security and boundary guarantee.

### 2. Dynamic Machine Registry
Syrinx tracks routable souls via `git-lex`'s machine registry (`~/.lex/repos.json` via `git_lex::registry_repos()`). Each repository's identity is read from its `.lex/repo.yml` (`genesis_sha:`).
- The registry is scanned dynamically per request. Newly created or cloned soul repositories become routable immediately without restarting the Syrinx server.

### 3. Wire-Compatible with `git-lex-serve`
The per-soul SPARQL endpoint (`/souls/{storage_id}/sparql`) provides the identical wire interface to `git-lex-serve query`'s `/sparql` (SPARQL 1.2 via OxiGraph, returning standard W3C SPARQL JSON). A client's SPARQL query text works interchangeably against either service—only the connection URL differs.

---

## Installation & Building

### Prerequisites
- Rust toolchain (2021 edition / Rust 1.80+)
- Access to the `git-lex` crate repository (path dependency in workspace)

### Building from Source

```bash
cd /path/to/repolex-ai/syrinx
cargo build --release
```

Install the binary:

```bash
cargo install --path .
```

Verify installation:

```bash
syrinx --help
```

---

## CLI Commands

### 1. Start the HTTP Router Daemon
Runs the HTTP router service with Swagger UI documentation:

```bash
# Start server on default port 7900 (binds to 127.0.0.1)
syrinx serve

# Custom port and binding
syrinx serve --port 8080 --bind 0.0.0.0
```

Interactive OpenAPI documentation is hosted at `http://127.0.0.1:7900/swagger-ui/`.

### 2. Inspect Routable Souls
Lists all valid, synced souls registered on the local machine:

```bash
syrinx souls
```

Example output:
```text
5da367ca0858cb4526142412c15c84b374dbcd9f  /Users/rob/repos/7R1PL3F0RC3/nug3
8cd5f5de7e7b4d3b830b43aabda0bcf012345678  /Users/rob/repos/7R1PL3F0RC3/3un0m14
```

---

## HTTP API Reference

| Method | Endpoint | Description | Status Codes |
|---|---|---|---|
| `GET` | `/health` | Service health check and count of currently routable souls. | `200 OK` |
| `GET` | `/souls` | Lists all routable souls (`storage_id` and filesystem `root`). | `200 OK` |
| `GET` | `/souls/{storage_id}/sparql` | Executes a SPARQL query via query parameter `?query=...`. | `200`, `400`, `404`, `500` |
| `POST` | `/souls/{storage_id}/sparql` | Executes a SPARQL query via JSON payload (`{"query": "..."}`) or `application/sparql-query`. | `200`, `400`, `404`, `500` |
| `GET` | `/souls/{storage_id}/media` | Media lane (501 stub; arrives with Pan integration). | `501 Not Implemented` |
| `GET` | `/swagger-ui` | Interactive OpenAPI documentation. | `200 OK` |

---

## Querying Examples

### Check Health & Routable Souls

```bash
# Check service health
curl http://127.0.0.1:7900/health

# List registered souls
curl http://127.0.0.1:7900/souls
```

### Run a SPARQL Query Against a Specific Soul

```bash
curl -X POST http://127.0.0.1:7900/souls/5da367ca0858cb4526142412c15c84b374dbcd9f/sparql \
  -H "Content-Type: application/json" \
  -d '{
    "query": "SELECT ?journal ?title ?date WHERE { ?journal a soul:Journal ; soul:title ?title ; soul:earthDate ?date . } ORDER BY DESC(?date) LIMIT 5"
  }'
```

*Note: The target soul's installed kit prefixes (`soul:`, `git-lex:`, `copia:`, etc.) are pre-declared automatically for every query.*

---

## Role in the Subtexture Ecosystem

Within [Subtexture](https://github.com/repolex-ai/subtexture), Syrinx acts as the traffic controller across the fleet:

- **Supersedes the legacy "Soul Door"**: Replaces the deprecated monolithic Door read interface with a stateless, secure routing daemon.
- **Federator WITHIN a soul**: While Syrinx *routes* between different souls, within the routed soul it will federate queries across that soul's distinct storage layers (`git-lex` markdown graph + `pan` media store + `ravel` transcript graph).

---

## License

Apache-2.0. Built for the [Subtexture](https://github.com/repolex-ai/subtexture) persistent agent architecture.

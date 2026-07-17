# Syrinx

**One endpoint over many souls.** Routes a request addressed to a `storage_id`
(the soul's genesis SHA) to that ONE soul's git-lex store, runs it there, and
relays the result. A **router, not a federator** — nothing is merged, and there
is never a default soul.

```
syrinx serve --port 7900      # foreground; swagger at /swagger-ui
syrinx souls                  # list routable souls from ~/.lex/repos
```

- `GET  /souls` — the routable souls (machine registry ∩ synced identity)
- `GET/POST /souls/{storage_id}/sparql` — identical surface to
  `git-lex-serve query`'s `/sparql` (SPARQL 1.2 via oxigraph rdf-12, W3C
  results). The routed soul's own kit prefixes apply.
- `GET /souls/{storage_id}/media` — 501 stub (files lane lands with
  Pan-in-git-lex mode)
- `GET /health`

**Boundary-identity rule:** malformed `storage_id` = 400, unknown = 404,
no fallback of any kind. Soul isolation is the core security contract.

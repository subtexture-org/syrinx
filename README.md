# Syrinx

One address for the [Subtexture](https://github.com/repolex-ai/subtexture) stack.

A squaddie's data lives in up to four stores, each served by its own daemon:
its writing in git-lex (gitlexd), its media in Pan (pand), its conversation
transcripts in ravel (raveld), and its timeline in Horae (horaed). Syrinx is
one port that answers questions about one squaddie across all four.

- **Read-only.** Syrinx changes nothing anywhere. Squaddies write through each
  engine's own tool.
- **Keeps none of the stores' contents.** No database, no file. The one
  thing held, in memory and rebuilt from the stores, is what each store says
  about its own named graphs (kind, owner, visibility), so a query can find
  the stores to ask: `GRAPH ?store { ... } SERVICE ?store { ... }`. Started
  with `--graphs-from <ids or names, or all>`; see `syrinx guide`.
- **One squaddie per request, named in the path.** There is no default squaddie.
  A missing, malformed, unknown or ambiguous name is an error.
- **Every answer is labelled** with the squaddie, the engine and the store it
  came from. Two squaddies' data never share an answer.
- **Every answer names its caller**, when the caller proved who it is, and
  says `null` when it did not. See [Who is asking](#who-is-asking).
- **An engine that is down or has no store for the squaddie is reported in the
  answer.** It does not fail the engines that did answer.
- **Depends on no engine's code.** It talks to the daemons over HTTP only.

## Build and run

```bash
cargo build --release
./target/release/syrinx serve          # listens on 127.0.0.1:7405
./target/release/syrinx squad          # print who the daemons hold, and exit
```

| Flag | Environment variable | Default |
|---|---|---|
| `--port` | `SYRINX_PORT` | `7405` |
| `--bind` | | `127.0.0.1` |
| `--gitlexd` | `SYRINX_GITLEXD` | `http://127.0.0.1:7880` |
| `--pand` | `SYRINX_PAND` | `http://127.0.0.1:7401` |
| `--raveld` | `SYRINX_RAVELD` | `http://127.0.0.1:7881` |
| `--horaed` | `SYRINX_HORAED` | `http://127.0.0.1:1220` |
| `--timeout` | | `30` seconds per question to one daemon |
| `--identity-keys` | `SYRINX_IDENTITY_KEYS` | `~/.lex/identity/jwks.json` |

## From the command line

```bash
syrinx sparql "<sparql>"                 # your own stores (your token is read from `git lex identity token`)
syrinx sparql m4xx "<sparql>"            # the stores of the one named, by name
syrinx sparql --engine ravel "<sparql>"  # one store, as written
cat query.rq | syrinx sparql -           # the query from standard input
syrinx guide                             # how to write a query: the stores, their names, worked examples
```

With no `--engine`, SPARQL text names its stores itself in `SERVICE` blocks
(see below). The optional squaddie name comes first, the same order as
`pan query` and `ravel query`.

Rows go to standard output, one per line, tab-separated, under a header
line of variable names, each value written as N-Triples writes it
(`<iri>`, `"text"`, `"5"^^<datatype>`). `--json` prints W3C SPARQL JSON
results instead. Who asked, which stores answered and any error go to
standard error, so the output can be piped. The exit code is 1 when the
question was not answered.

`SYRINX_TOKEN` supplies a token directly; `SYRINX_URL` or `--syrinx` says
where Syrinx listens.

## Who is asking

A squaddie proves who it is with the token git-lex gives it, sent in the
standard header:

```bash
curl -H "Authorization: Bearer $(git lex identity token)" localhost:7405/whoami
```

The token is a JSON Web Token the squaddie signs with its own Ed25519 key.
The check is done by tessera, the library every daemon in the stack uses for
it, against the list of squaddies' public keys that git-lex keeps
on the machine (`~/.lex/identity/jwks.json`), and re-reads that file when it
meets a key it does not know.

- **No header:** the request is answered, and `caller` in the answer is `null`.
- **A valid token:** `caller` is `{"squaddie": "<name>", "actor": null}`.
- **A valid service's token** (below): `caller` is
  `{"squaddie": "<name of the one it acts for>", "actor": "<service name>"}`.
- **A token that fails the check:** `401`, with the reason in the body and in
  `WWW-Authenticate`. A broken token is never treated as no token.

### A service acting for someone

A server, such as an admin UI, does not hold anyone's key. It has its own
key, and the person or squaddie it acts for signs a grant for it:

```bash
git lex identity grant subtexture-ui --scope "syrinx:read pan:read"   # run by the one it acts for
curl -H "Authorization: Bearer $(git lex identity token --service subtexture-ui)" localhost:7405/whoami
```

Syrinx checks the grant against the grantor's listed key, checks that the
grant is still on the machine's list (`grants.json`, beside the key list,
read on every request, so `git lex identity revoke` takes effect at once),
and checks the token against the key the grant names. The answer's `caller`
then says both who the request is for and which service sent it. `/me` is
the one the service acts for.

A grant also carries scope words (`syrinx:read`, `pan:read`, ...). Syrinx
reads them and does not enforce them yet; the words are still under review.
Nobody is refused for scope, and nobody is refused for who they are.

With a token, a squaddie does not need to name itself. `/me` is the squaddie
the token proved:

```bash
curl -X POST localhost:7405/me/sparql \
  -H "Authorization: Bearer $(git lex identity token)" \
  -H 'content-type: application/sparql-query' --data-binary @query.rq
```

In that query `SERVICE pan:` is the caller's own Pan store. `/me` with no
token is `401`. `/squad/{name}/...` still names any squaddie's stores explicitly.

Nothing else in a request says who is calling: not the name in the path, not a
field in the body. The name in the path says whose store is being asked about.

Syrinx refuses nobody for who they are yet: any identified caller, and
any unidentified one, may ask about any squaddie's stores. It identifies
the caller, shows it in every answer, and passes the header on unchanged to
gitlexd, pand, raveld and horaed so each can check it for itself.

What is checked, in order: the signature type is Ed25519 and is not taken
from the token; the token's key id selects one listed key; the signature
verifies with that key; the token's subject is exactly the address the key list gives for that key
(its `sub` member; a key listed before 2026-11-19 has none, and for it the
address is `https://repolex.ai/soul/Soul/` then the squaddie's id); the token is not dated in the future, has not expired, and lasts no
more than 24 hours; and it is addressed to `subtexture`.

## Names

A squaddie is known by its user name, as it stands in addresses: `m4xx`, in
`/squad/m4xx/...`. That is the only way to name one. The id of the first
commit in its repository is used inside Syrinx to line the daemons' lists up,
and is never accepted in a request, never shown in an answer and never put in
an address (goodlux, 2026-11-20).

Each squaddie also has `roots`: for every engine whose daemon says, where the
addresses in that store start (`https://repolex.ai/7r1pl3f0rc3/m4xx/`). Only
gitlexd says so today. A query sent to Syrinx is read against the squaddie's
git-lex root, so a short address works:

```sparql
SELECT ?p ?o WHERE { SERVICE <https://repolex.ai/ontology/git-lex/> { <soul/Journal/day-8> ?p ?o } }
```

The stores are changing the shape of their addresses one engine at a time. If
a block names an address under the squaddie's root and goes to a store that does
not use that root, nothing there can match it. Syrinx says so in that block's
entry in `sources`, as `note`.

## Routes

| Method | Route | What it does |
|---|---|---|
| `GET` | `/health` | Syrinx's version, and whether each daemon answers |
| `GET` | `/openapi.json` | These routes described in OpenAPI 3.1, for any standard client or viewer (Swagger UI, Redoc, code generators) |
| `GET` | `/whoami` | Who the caller is, as Syrinx sees it, and the stores listed for them |
| | `/me/...` | The question routes below (`/me/{engine}/sparql`, `/me/query`, `/me/sparql`, `/me/turns-near-images`) for the caller's own stores. Needs a token |
| `GET` | `/squad` | The members of the squad, and which engines hold a store for each. Nothing else is listed here |
| `GET` | `/squad/{name}` | One squaddie |
| `POST` | `/squad/{name}/{engine}/sparql` | One SPARQL question to one store. `{engine}` is `git-lex`, `pan`, `ravel` or `horae` |
| `POST` | `/squad/{name}/query` | One SPARQL question per engine, answered together |
| `POST` | `/squad/{name}/sparql` | One SPARQL question with `SERVICE` blocks, one block per engine, joined by Syrinx (trial) |
| `POST`, `GET` | `/{app}/{squad}/{name}/sparql` | One store on the stack-wide path, such as `/pan/7r1pl3f0rc3/s3lk13/sparql`: the same path the daemon answers on its own port, and the same answer |
| `GET` | `/squad/{name}/turns-near-images` | Pan's newest images, each with ravel's conversation turns from within N minutes |

### One question to one store

The body is the SPARQL text, or JSON `{"query": "..."}`.

```bash
curl -X POST localhost:7405/squad/m4xx/ravel/sparql \
  --data 'SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }'
```

```json
{
  "caller": null,
  "squaddie": { "name": "m4xx", "squad": "7r1pl3f0rc3", "stores": [ ... ], "as_of": { ... } },
  "engine": "ravel", "status": "ok",
  "result": { "head": { "vars": ["n"] }, "results": { "bindings": [ ... ] } }
}
```

At the top level of every response `squaddie` is the squaddie's full record and
`caller` is who asked. Inside per-engine answers and `sources`, `squaddie` is the
name. `result` is W3C SPARQL results JSON, as the engine
returned it. `status` is
one of:

| `status` | Meaning | HTTP code on this route |
|---|---|---|
| `ok` | answered | 200 |
| `no_store` | that engine has no store for this squaddie | 404 |
| `engine_down` | that daemon did not answer | 503 |
| `bad_query` | the engine rejected the SPARQL | 400 |
| `error` | the engine failed some other way | 502 |
| `denied` | the caller may not read this store (not enforced yet) | 403 |

Every answer also carries `as_of` when the daemon reports how current its
store is, read just before the question was sent:

| Engine | `as_of` | Meaning |
|---|---|---|
| `git-lex` | `synced_to`, `syncing`, `last_error` | the commit the graph was built from, and whether a newer build is running |
| `ravel` | `last_sync`, `last_error` | when the transcripts were last copied in |
| `pan` | absent | pand reports nothing; its store is the original |

A document saved after `synced_to`, or a turn spoken after `last_sync`, is
not in the answer yet.

Each engine keeps its facts in its own named graphs and vocabulary, so a
question written for one engine will not run unchanged on another.

### One question per engine

```bash
curl -X POST localhost:7405/squad/m4xx/query -H 'content-type: application/json' -d '{
  "queries": {
    "git-lex": "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }",
    "ravel":   "SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }"
  }
}'
```

Returns `{"squaddie": {...}, "answers": [...]}` with one labelled answer per
engine, in the shape above. This route returns 200 whenever the squaddie is
known; read each answer's `status`.

### One question across engines, with SERVICE (trial)

`SERVICE` is the standard SPARQL way to name another store inside one query
(SPARQL 1.1 Federated Query). Send one query and put each engine's part in
its own block. Syrinx sends each block to that engine's store for the squaddie
in the address, and joins the answers.

```sparql
PREFIX pan:   <https://repolex.ai/ontology/pan/>
PREFIX ravel: <https://repolex.ai/ontology/ravel/>
PREFIX xsd:   <http://www.w3.org/2001/XMLSchema#>
SELECT ?image ?turn WHERE {
  SERVICE pan: {
    SELECT ?image ?requested WHERE {
      ?image a pan:Image ; pan:renderRequestDate ?requested .
      FILTER(?requested >= "2026-11-12T00:00:00Z"^^xsd:dateTime)
    } ORDER BY DESC(?requested) LIMIT 20
  }
  SERVICE ravel: {
    SELECT ?turn ?ts WHERE {
      GRAPH ?g { ?turn ravel:timestamp ?ts }
      FILTER(?ts >= "2026-11-11T00:00:00Z"^^xsd:dateTime)
    }
  }
  BIND(?ts - ?requested AS ?gap)
  FILTER(?gap >= "-PT5M"^^xsd:dayTimeDuration && ?gap <= "PT5M"^^xsd:dayTimeDuration)
}
```

```bash
curl -X POST localhost:7405/squad/w4r3z/sparql \
  -H 'content-type: application/sparql-query' --data-binary @query.rq
```

The answer carries `result` (W3C SPARQL results) and `sources`: one entry
per block that was sent, with the store, the row count, the time taken and
the exact text sent.

Things to know:

- **The engine names** are the engines' ontology namespaces:
  `<https://repolex.ai/ontology/git-lex/>`,
  `<https://repolex.ai/ontology/pan/>` and
  `<https://repolex.ai/ontology/ravel/>`. With the prefix declared, write
  `SERVICE pan:`. Syrinx sends a block only to the store of the squaddie in
  the address. It never sends a query to any other address, and a block
  cannot name another squaddie.
- **Blocks are asked ahead, together.** Before evaluating, Syrinx sends
  every block: different engines at the same time, and two blocks for the
  same engine one after the other, so no daemon gets two questions from
  one request at once. The wait is the slowest engine, not the sum.
  The evaluator rewrites a query before it sends each block, so `sent` in
  `sources` can read differently from what you wrote; it asks the same
  thing.
  `/query` asks its engines together the same way.
- **Bound every block yourself.** Each block is sent as written. Rows found
  in one block are not passed into the next, so an unbounded block fetches
  everything in that store. Put a date `FILTER` or a `LIMIT` inside it.
- **Pan's dates are real dates.** All six (`pan:renderRequestDate`,
  `pan:mediaCreatedDate`, `pan:createdDate`, `pan:updatedDate`,
  `pan:producedDate`, `pan:enrichmentCompleteDate`) are `xsd:dateTime`
  (Pan a29e2af, 2026-11-15). Compare them with
  `"2026-11-12T00:00:00Z"^^xsd:dateTime`. A comparison against a plain
  string matches nothing.
- **Never add a duration to a time.** `?t + "PT5M"^^xsd:dayTimeDuration`
  returns nothing for about half of all inputs, with no error, because of
  a fault in the SPARQL library all the engines share. Subtract instead:
  compare the difference of two times as above, or write
  `?t - "-PT5M"^^xsd:dayTimeDuration`.
- **ravel needs `GRAPH ?g { ... }`** inside its block.
- **git-lex repeats rows without a graph clause.** It keeps each fact in a
  current graph and a history graph. For current facts, wrap the block in
  `GRAPH <https://repolex.ai/git-lex/NamedGraph/now> { ... }`.
- **A join that follows links needs two calls today.** "These notes, and
  the images they point to" cannot be bounded by a date in the second
  block. Ask the first store, then send the ids you got to the second
  inside `VALUES ?image { ... }`.
- A query with no `SERVICE` block reads nothing, because Syrinx holds no
  data.

### Turns near images

```bash
curl 'localhost:7405/squad/w4r3z/turns-near-images?minutes=5&images=20'
```

The images most recently asked for, each with ravel's conversation turns
from within `minutes` of that moment. The moment is the image's
`pan:renderRequestDate`. An image that does not carry that field is not
listed, and no other date stands in for it.

| Parameter | Default | Range |
|---|---|---|
| `minutes` | 5 | 1 to 1440 |
| `images` | 20 | 1 to 200 |
| `text_chars` | 120 | 0 to 2000, how much of each turn to return |

Each image carries `render_requested`, `turn_count`, `turns`, and
`more_turns_not_shown` when there were more than 200. `sources` gives Pan's
and ravel's status.

## Errors about the squaddie name

| Code | When |
|---|---|
| 400 | the request names no squaddie, or what it gives is not a name |
| 404 | no daemon lists that squaddie |
| 409 | the name matches more than one store |
| 503 | the squaddie was not found and a daemon was down, so it cannot be ruled out |

## License

Apache-2.0.

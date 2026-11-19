# Syrinx

One address for the [Subtexture](https://github.com/repolex-ai/subtexture) stack.

An agent's data lives in up to three stores, each served by its own daemon:
its writing in git-lex (gitlexd), its media in Pan (pand), and its conversation
transcripts in ravel (raveld). Syrinx is one port that answers questions about
one agent across all three.

- **Read-only.** Syrinx changes nothing anywhere. Agents write through each
  engine's own tool.
- **Keeps no data.** No database, no cache, no config file of agents. It can
  be stopped or left out and nothing is lost.
- **One agent per request, named in the path.** There is no default agent.
  A missing, malformed, unknown or ambiguous id is an error.
- **Every answer is labelled** with the agent, the engine and the store it
  came from. Two agents' data never share an answer.
- **Every answer names its caller**, when the caller proved who it is, and
  says `null` when it did not. See [Who is asking](#who-is-asking).
- **An engine that is down or has no store for the agent is reported in the
  answer.** It does not fail the engines that did answer.
- **Depends on no engine's code.** It talks to the daemons over HTTP only.

## Build and run

```bash
cargo build --release
./target/release/syrinx serve          # listens on 127.0.0.1:7405
./target/release/syrinx agents         # print who the daemons hold, and exit
```

| Flag | Environment variable | Default |
|---|---|---|
| `--port` | `SYRINX_PORT` | `7405` |
| `--bind` | | `127.0.0.1` |
| `--gitlexd` | `SYRINX_GITLEXD` | `http://127.0.0.1:7880` |
| `--pand` | `SYRINX_PAND` | `http://127.0.0.1:7401` |
| `--raveld` | `SYRINX_RAVELD` | `http://127.0.0.1:7881` |
| `--timeout` | | `30` seconds per question to one daemon |
| `--identity-keys` | `SYRINX_IDENTITY_KEYS` | `~/.lex/identity/jwks.json` |

## From the command line

```bash
syrinx query "<sparql>"              # your own stores (your token is read from `git lex identity token`)
syrinx query 495d8c "<sparql>"       # that agent's stores
syrinx query --engine ravel "<sparql>"   # one store, as written
cat query.rq | syrinx query -        # the query from standard input
```

A saved query is run by its name, with its parameters as `name=value`,
the same as `git lex query`:

```bash
syrinx queries                                         # what you have, and what each takes
syrinx query changed-since since=2026-11-01T00:00:00-08:00
syrinx query 495d8c soul/recent                        # another agent's, by <kit>/<name>
```

With no `--engine`, SPARQL text names its stores itself in `SERVICE` blocks
(see below). The optional agent id comes first, the same order as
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

An agent proves who it is with the token git-lex gives it, sent in the
standard header:

```bash
curl -H "Authorization: Bearer $(git lex identity token)" localhost:7405/whoami
```

The token is a JSON Web Token the agent signs with its own Ed25519 key.
Syrinx checks it against the list of agents' public keys that git-lex keeps
on the machine (`~/.lex/identity/jwks.json`), and re-reads that file when it
meets a key it does not know.

- **No header:** the request is answered, and `caller` in the answer is `null`.
- **A valid token:** `caller` is `{"agent": "<full id>", "actor": null}`.
- **A valid service's token** (below): `caller` is
  `{"agent": "<full id of the one it acts for>", "actor": "<service name>"}`.
- **A token that fails the check:** `401`, with the reason in the body and in
  `WWW-Authenticate`. A broken token is never treated as no token.

### A service acting for someone

A server, such as an admin UI, does not hold anyone's key. It has its own
key, and the person or agent it acts for signs a grant for it:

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

With a token, an agent does not need to name itself. `/me` is the agent
the token proved:

```bash
curl -X POST localhost:7405/me/sparql \
  -H "Authorization: Bearer $(git lex identity token)" \
  -H 'content-type: application/sparql-query' --data-binary @query.rq
```

In that query `SERVICE pan:` is the caller's own Pan store. `/me` with no
token is `401`. `/agents/{id}/...` still names any agent's stores explicitly.

Nothing else in a request says who is calling: not the id in the path, not a
field in the body. The id in the path says whose store is being asked about.

Syrinx refuses nobody for who they are yet: any identified caller, and
any unidentified one, may ask about any agent's stores. It identifies
the caller, shows it in every answer, and passes the header on unchanged to
gitlexd, pand and raveld so each can check it for itself.

What is checked, in order: the signature type is Ed25519 and is not taken
from the token; the token's key id selects one listed key; the signature
verifies with that key; the token's subject is exactly the address the key list gives for that key
(its `sub` member; a key listed before 2026-11-19 has none, and for it the
address is `https://repolex.ai/soul/Soul/` then the agent's id); the token is not dated in the future, has not expired, and lasts no
more than 24 hours; and it is addressed to `subtexture`.

## Agent ids

An agent's id is the id of the first commit in its repo. Syrinx accepts the
first 6 characters, the full 40, or anything between, and checks whatever it
is given against what the daemons list.


### Names and short addresses

An agent's name, as it stands in addresses (`m4xx`), is accepted wherever an
id is: `/agents/m4xx/...`. A name always has a letter from g to z, so it is
never read as an id. `/agents` and `/whoami` give it as `username`.

Each agent also has `roots`: for every engine whose daemon says, where the
addresses in that store start (`https://repolex.ai/7r1pl3f0rc3/m4xx/`). Only
gitlexd says so today. A query sent to Syrinx is read against the agent's
git-lex root, so a short address works:

```sparql
SELECT ?p ?o WHERE { SERVICE <https://repolex.ai/ontology/git-lex/> { <soul/Journal/day-8> ?p ?o } }
```

The stores are changing the shape of their addresses one engine at a time. If
a block names an address under the agent's root and goes to a store that does
not use that root, nothing there can match it. Syrinx says so in that block's
entry in `sources`, as `note`.

## Routes

| Method | Route | What it does |
|---|---|---|
| `GET` | `/health` | Syrinx's version, and whether each daemon answers |
| `GET` | `/openapi.json` | These routes described in OpenAPI 3.1, for any standard client or viewer (Swagger UI, Redoc, code generators) |
| `GET` | `/whoami` | Who the caller is, as Syrinx sees it, and the stores listed for them |
| | `/me/...` | The question routes below (`/me/{engine}/sparql`, `/me/query`, `/me/sparql`, `/me/queries`, `/me/queries/{name}`, `/me/turns-near-images`) for the caller's own stores. Needs a token |
| `GET` | `/agents` | Every agent, and which engines hold a store for it |
| `GET` | `/agents/{id}` | One agent |
| `POST` | `/agents/{id}/{engine}/sparql` | One SPARQL question to one store. `{engine}` is `git-lex`, `pan` or `ravel` |
| `POST` | `/agents/{id}/query` | One SPARQL question per engine, answered together |
| `POST` | `/agents/{id}/sparql` | One SPARQL question with `SERVICE` blocks, one block per engine, joined by Syrinx (trial) |
| `GET` | `/agents/{id}/queries` | The agent's saved queries, and what each takes |
| `POST` | `/agents/{id}/queries/{name}` or `.../{kit}/{name}` | Run a saved query by name, with parameters |
| `GET` | `/agents/{id}/turns-near-images` | Pan's newest images, each with ravel's conversation turns from within N minutes |

### One question to one store

The body is the SPARQL text, or JSON `{"query": "..."}`.

```bash
curl -X POST localhost:7405/agents/b5f080/ravel/sparql \
  --data 'SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }'
```

```json
{
  "caller": null,
  "agent": { "id": "b5f080", "name": "m4xx", "genesis": "b5f080a1...", "stores": { ... }, "as_of": { ... } },
  "engine": "ravel", "store": "b5f080", "status": "ok",
  "result": { "head": { "vars": ["n"] }, "results": { "bindings": [ ... ] } }
}
```

At the top level of every response `agent` is the agent's full record and
`caller` is who asked. Inside per-engine answers and `sources`, `agent` is the
short id, as a label. `result` is W3C SPARQL results JSON, as the engine
returned it. `status` is
one of:

| `status` | Meaning | HTTP code on this route |
|---|---|---|
| `ok` | answered | 200 |
| `no_store` | that engine has no store for this agent | 404 |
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
curl -X POST localhost:7405/agents/b5f080/query -H 'content-type: application/json' -d '{
  "queries": {
    "git-lex": "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }",
    "ravel":   "SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }"
  }
}'
```

Returns `{"agent": {...}, "answers": [...]}` with one labelled answer per
engine, in the shape above. This route returns 200 whenever the agent is
known; read each answer's `status`.

### One question across engines, with SERVICE (trial)

`SERVICE` is the standard SPARQL way to name another store inside one query
(SPARQL 1.1 Federated Query). Send one query and put each engine's part in
its own block. Syrinx sends each block to that engine's store for the agent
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
curl -X POST localhost:7405/agents/495d8c/sparql \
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
  `SERVICE pan:`. Syrinx sends a block only to the store of the agent in
  the address. It never sends a query to any other address, and a block
  cannot name another agent.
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

### Saved queries, by name

A saved query is a document in an agent's git-lex repo, under
`<Kit>/Query/<name>.md`, whose first fenced block is the SPARQL. git-lex
writes its text and its parameters into the graph, and Syrinx reads them
from there, so one saved query runs the same through `git lex query` and
through Syrinx.

```bash
curl localhost:7405/agents/b5f080/queries
curl -X POST localhost:7405/agents/b5f080/queries/soul/changed-since \
  -H 'content-type: application/json' \
  -d '{"parameters": {"since": "2026-11-01T00:00:00-08:00"}}'
```

- **The name** is `<name>`, or `<kit>/<name>` when more than one kit has
  that name (a bare name that matches two is `409`, listing them).
- **Which stores it asks** is in its own text. With `SERVICE` blocks it is
  run across the agent's stores. With none it is sent to the git-lex store
  it was saved in.
- **A parameter is declared** in the document as `name[:kind][=default]`
  and used in the query as `?name`. No default means it must be given. The
  kinds are `string`, `integer`, `decimal`, `boolean`, `date`, `dateTime`
  and `iri`. No kind means text, always: nothing is guessed from how a
  value looks, so `being=42` is the text 42.
- **A value is put into the parsed query** in place of the variable. It is
  never pasted into the text, so nothing a caller sends can change what
  the query asks.
- **Every refusal names the parameter** (`400`): a name the query does not
  declare, one that is missing with no default, a value that does not fit
  its kind, a declared parameter the query never uses.
- The answer carries `query`: the saved query, what was given, and `sent`,
  the text that was run.

### Turns near images

```bash
curl 'localhost:7405/agents/495d8c/turns-near-images?minutes=5&images=20'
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

## Errors about the agent id

| Code | When |
|---|---|
| 400 | the request names no agent, or the id is not 6 to 40 hex characters |
| 404 | no daemon lists that agent |
| 409 | the id matches more than one agent |
| 503 | the agent was not found and a daemon was down, so it cannot be ruled out |

## License

Apache-2.0.

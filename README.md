# Syrinx

One address for the [Subtexture](https://github.com/subtexture-org/subtexture) stack.

A squaddie's data lives in up to four stores, each served by its own daemon:
its writing in git-lex (gitlexd), its media in Pan (pand), its conversation
transcripts in ravel (raveld), its timeline in Horae (horaed), and the scores given to its images in Punctum (punctumd). Syrinx is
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
./target/release/syrinx serve          # listens on 127.0.0.1:7400
./target/release/syrinx squad          # print who the daemons hold, and exit
```

As a daemon, the way the rest of the stack runs:

```bash
syrinx daemon start            # in the background; log at ~/.local/state/subtexture/logs/syrinx.log
syrinx daemon status [--json]  # asks /syrinx/health; exit 0 healthy, 1 stopped or unhealthy
syrinx daemon restart
syrinx daemon stop
syrinx daemon run              # in the foreground, process id recorded (for launchd)
```

The process id is kept in `~/.local/state/subtexture/run/syrinx.pid`.
`syrinx serve` stays as it was, with no process id recorded.

| Flag | Environment variable | Default |
|---|---|---|
| `--port` | `SYRINX_PORT` | `7400` |
| `--bind` | | `127.0.0.1` |
| `--gitlexd` | `SYRINX_GITLEXD` | `http://127.0.0.1:7401` |
| `--pand` | `SYRINX_PAND` | `http://127.0.0.1:7403` |
| `--raveld` | `SYRINX_RAVELD` | `http://127.0.0.1:7402` |
| `--horaed` | `SYRINX_HORAED` | `http://127.0.0.1:7405` |
| `--punctumd` | `SYRINX_PUNCTUMD` | `http://127.0.0.1:7404` |
| `--timeout` | | `30` seconds per question to one daemon |
| `--identity-keys` | `SYRINX_IDENTITY_KEYS` | `~/.config/subtexture/identity/jwks.json`, or `~/.lex/identity/jwks.json` where that is still the one in use |

### Settings files

Syrinx needs no settings file. When one is there, each setting is taken from
the first of these that gives it:

1. the command line, or the environment variable in the table above
2. `~/.config/subtexture/syrinx/config.toml`, Syrinx's own file
3. for a port, the `[ports]` table of `~/.config/subtexture/config.toml`, the
   file the whole stack shares
4. the built-in default

Syrinx's own file, every line optional:

```toml
port = 7400
bind = "127.0.0.1"
timeout = 30                  # seconds to wait for one daemon
graphs_from = ["all"]
ontologies = "/path/to/ontology"  # else the copies built into Syrinx
identity_keys = "/path/to/jwks.json"

[daemons]                     # a whole address, for a daemon somewhere else
pan = "http://127.0.0.1:7403"
```

The shared file's ports, by app name:

```toml
[ports]
syrinx = 7400
gitlex = 7401                 # git-lex is read as the same
pan = 7403
ravel = 7402
horae = 7405
punctum = 7404
```

A setting Syrinx does not know stops it at start with the file and the line,
so a mistyped name is never passed over. `SUBTEXTURE_CONFIG_DIR` moves the
whole `~/.config/subtexture` folder. `GET /syrinx/health` says under `config`
which files were looked for and which were found.

## From the command line

```bash
syrinx query                             # list your stored queries: id, service, title
syrinx query '<soul/Query/recent>'       # run that stored query, named by its id
syrinx query '<soul/Query/changed-since>' since=2026-11-01T00:00:00-08:00   # with a parameter
syrinx sparql "<sparql>"                 # your own stores (your token is read from `git lex identity token`)
syrinx sparql juniper7 "<sparql>"            # the stores of the one named, by name
syrinx sparql --engine ravel "<sparql>"  # one store, as written
cat query.rq | syrinx sparql -           # the query from standard input
syrinx guide                             # how to write a query: the stores, their names, worked examples
```

`query '<id>'` runs a stored query: a Query document saved in your soul or
delivered by a kit. `sparql "<text>"` runs SPARQL you type. The id is written
exactly as stored, angle brackets included, and in single quotes because a
shell reads `<` as a file. A stored query's
`service` says where it runs: `git-lex`, `pan`, `ravel`, `horae` or `punctum`
is that one store of yours, and `syrinx` is a query with `SERVICE` blocks that
Syrinx joins. gitlexd finds the query and fills in its parameters
(`POST /git-lex/{squad}/{name}/query`, which Syrinx passes on); Syrinx
runs it. Every other tool runs only its own service's queries.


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
curl -H "Authorization: Bearer $(git lex identity token)" localhost:7400/whoami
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
curl -H "Authorization: Bearer $(git lex identity token --service subtexture-ui)" localhost:7400/whoami
```

Syrinx checks the grant against the grantor's listed key, checks that the
grant is still on the machine's list (`grants.json`, beside the key list,
read on every request, so `git lex identity revoke` takes effect at once),
and checks the token against the key the grant names. The answer's `caller`
then says both who the request is for and which service sent it.

A grant also carries scope words (`syrinx:read`, `pan:read`, ...). Syrinx
reads them and does not enforce them yet; the words are still under review.
Nobody is refused for scope, and nobody is refused for who they are.

Nothing else in a request says who is calling: not the name in the path, not a
field in the body. The name in the path says whose store is being asked about.

Syrinx refuses nobody for who they are yet: any identified caller, and
any unidentified one, may ask about any squaddie's stores. It identifies
the caller, shows it in every answer, and passes the header on unchanged to
gitlexd, pand, raveld, horaed and punctumd so each can check it for itself.

What is checked, in order: the signature type is Ed25519 and is not taken
from the token; the token's key id selects one listed key; the signature
verifies with that key; the token's subject is exactly the address the key list gives for that key
(its `sub` member; a key listed before 2026-11-19 has none, and for it the
address is `https://subtexture.org/soul/Soul/` then the squaddie's id); the token is not dated in the future, has not expired, and lasts no
more than 24 hours; and it is addressed to `subtexture`.

## Names

A squaddie is known by its user name, as it stands in addresses: `juniper7`, in
`/pan/0rchard/juniper7/...`. That is the only way to name one. The id of the first
commit in its repository is used inside Syrinx to line the daemons' lists up,
and is never accepted in a request, never shown in an answer and never put in
an address.

Each squaddie also has `roots`: for every engine whose daemon says, where the
addresses in that store start (`https://subtexture.org/0rchard/juniper7/`). Only
gitlexd says so today. A query sent to Syrinx is read against the squaddie's
git-lex root, so a short address works:

```sparql
SELECT ?p ?o WHERE { SERVICE <https://subtexture.org/ontology/git-lex/> { <soul/Journal/day-8> ?p ?o } }
```

The stores are changing the shape of their addresses one engine at a time. If
a block names an address under the squaddie's root and goes to a store that does
not use that root, nothing there can match it. Syrinx says so in that block's
entry in `sources`, as `note`.

### A Pan image's file

pand serves an image's bytes by its bare id, from any store, and Syrinx
passes the same path on:

```sh
curl -o k7m2p9q4.png -H "Authorization: Bearer $(git lex identity token)" \
  http://127.0.0.1:7400/pan/media/k7m2p9q4
```

`syrinx guide`, under QUERYING PAN, goes from an image's id to its facts,
its set and its file, and says which SERVICE address is whose Pan store.

## Routes

Every path under an app's name is the path that app's daemon answers on its
own port. The shape is the same across the stack:

```
/{app}/{squad}/{name}/...        /pan/0rchard/r0wan/sparql
```

`{app}` is `git-lex`, `pan`, `ravel`, `horae` or `punctum`. `{squad}` and `{name}` are the
names on record. So a client needs one port, 7400, and can still go straight
to a daemon with the same path.

| Method | Route | What it does |
|---|---|---|
| `GET` | `/syrinx/health` | Syrinx's version, each daemon's latest answer, the stores listed, the last two hours of requests, the graph descriptions held, and what the access check has seen. Answered from memory. `/health` is the same |
| `GET` | `/syrinx/stores` | Every store the daemons list, by squad and name, and which apps hold it |
| `GET` | `/openapi.json` | These routes described in OpenAPI 3.1 |
| `GET` | `/syrinx/whoami` | Who the caller is, as Syrinx sees it. `/whoami` is the same |
| `GET` | `/squad` | The members of the squad, and which apps hold a store for each. Nothing else is listed here |
| `GET` | `/squad/{name}` | One squaddie |
| `POST`, `GET` | `/{app}/{squad}/{name}/sparql` | One SPARQL query to one store, answered as the daemon answers: the standard results document, or n-triples for a `CONSTRUCT` |
| `GET` | `/{app}/...` | Anything else that reads (`/pan/stores`, `/pan/0rchard/r0wan/media`, `/ravel/0rchard/juniper7/stats`), passed to the daemon as it came and its answer passed back as it is |
| `POST` | `/git-lex/{squad}/{name}/query` | A stored query fetched from a soul, parameters filled in. Passed to gitlexd as it came; not run |
| `POST` | `/syrinx/{squad}/{name}/sparql` | Syrinx's own: one SPARQL query with `SERVICE` blocks, joined across stores |

A request that changes something (any other `POST`, `PUT`, `DELETE`) is not
passed on. Send it to the daemon's own port.

### One query to one store

```bash
curl -X POST localhost:7400/ravel/0rchard/juniper7/sparql \
  -H "Authorization: Bearer $(git lex identity token)" \
  -H 'content-type: application/sparql-query' \
  --data 'SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }'
```

```json
{ "head": { "vars": ["n"] }, "results": { "bindings": [ ... ] } }
```

The same request on raveld's own port (7402) gives the same answer. Each app
keeps its facts under its own names, so a query written for one app will not
always run unchanged on another; the shared `subtexture:` names do.

### One query joined across stores

`SERVICE` is the standard SPARQL way to name another store inside one query
(SPARQL 1.1 Federated Query). Send one query and put each engine's part in
its own block. Syrinx sends each block to that engine's store for the squaddie
in the address, and joins the answers.

When two blocks are joined and share a variable, Syrinx asks the first one
first and sends the second with the values found, as a VALUES list, so the
second store returns only the rows that can join (a bound join). Up to 1000
rows of values are sent; past that, or when a value is a blank node, the
block goes as written. Each block's `sources` entry shows the text sent and
says when it was narrowed. Blocks inside OPTIONAL are sent as written.

```sparql
PREFIX pan:   <https://subtexture.org/ontology/pan/>
PREFIX ravel: <https://subtexture.org/ontology/ravel/>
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
curl -X POST localhost:7400/syrinx/0rchard/wr3n/sparql \
  -H "Authorization: Bearer $(git lex identity token)" \
  -H 'content-type: application/sparql-query' --data-binary @query.rq
```

The answer carries `result` (W3C SPARQL results) and `sources`: one entry
per block that was sent, with the store, the row count, the time taken and
the exact text sent.

Things to know:

- **The engine names** are the engines' ontology namespaces:
  `<https://subtexture.org/ontology/git-lex/>`,
  `<https://subtexture.org/ontology/pan/>` and
  `<https://subtexture.org/ontology/ravel/>`. With the prefix declared, write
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
  `GRAPH <https://subtexture.org/git-lex/NamedGraph/now> { ... }`.
- **A join that follows links needs two calls today.** "These notes, and
  the images they point to" cannot be bounded by a date in the second
  block. Ask the first store, then send the ids you got to the second
  inside `VALUES ?image { ... }`.
- A query with no `SERVICE` block reads nothing, because Syrinx holds no
  data.

## Errors about the squaddie name

| Code | When |
|---|---|
| 400 | what the request gives is not a name |
| 404 | no daemon lists that squaddie |
| 409 | the name matches more than one store |
| 503 | the squaddie was not found and a daemon was down, so it cannot be ruled out |

## License

Apache-2.0.

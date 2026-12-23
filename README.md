# GUARDRAIL

Gathering Unanticipated Anomaly Reports and Diagnostics for Retrospective Analysis, Insight, and Learnings.

_Every failure tells a story. Guardrail collects the chapters._

## SurrealKit

Guardrail now includes a SurrealKit project scaffold under `database/`.

- Desired-state schema lives in `database/schema/guardrail.surql`
- SurrealKit metadata lives in `database/setup.surql`
- Seed data lives in `database/seed/`
- Schema smoke tests live in `database/tests/`

Use SurrealKit `1.0.0-rc.3` with SurrealDB 4.1. For the local Compose
database, load `deploy/.env` first so the root password is available.

```sh
export SURREALDB_HOST=ws://localhost:8000
export SURREALDB_NAMESPACE=guardrail
export SURREALDB_NAME=guardrail
export SURREALDB_USER=root
export SURREALDB_PASSWORD="$SURREALDB_ROOT_PASSWORD"
```

Common commands:

```sh
surrealkit sync
surrealkit test
surrealkit rollout status
```

Shared and Kubernetes-managed databases should use SurrealKit rollouts instead of direct sync.
Guardrail commits rollout manifests under `database/rollouts/`. The schema
Jobs managed by Flux run `surrealkit rollout start` and `surrealkit rollout
complete` for the latest manifest before the Guardrail services are reconciled.

To create a new rollout manifest after schema changes:

```sh
surrealkit rollout plan --name describe_the_change
```

Commit the new manifest, any SQL directory it creates under
`database/rollouts/`, and the corresponding changes in `database/snapshots/`.

## Web server tests and coverage

Run `python3 -B fuzz/web_coverage.py` to measure the regular Rust tests and
authorization fuzz corpus independently against the production web server.
See [coverage setup and CI thresholds](fuzz/README.md).

## Rust Builds

Day-to-day development uses Cargo's default debug profile:

```sh
cargo build
cargo run -p web
```

For a normal release build, use the existing release profile. It is currently
tuned for small binaries:

```sh
cargo build --release
```

For a local performance build with maximum optimization, use the `maxperf`
profile:

```sh
cargo build --profile maxperf
```

That writes binaries under `target/maxperf/`. For the strongest local build on
the current machine, use the helper script, which also enables
`-C target-cpu=native`:

```sh
dev/build-maxperf.sh
dev/build-maxperf.sh -p web
dev/build-maxperf.sh -p processor
```

Disable CPU-specific code generation when you need a more portable local
binary:

```sh
GUARDRAIL_MAXPERF_NATIVE=0 dev/build-maxperf.sh -p web
```

The Docker Compose stack under `deploy/` mirrors workrave-infra's Kubernetes
topology closely enough to run standalone, not just as a dev convenience:
SurrealDB, Valkey, and Garage (S3-compatible object storage, matching
production) back five separate `guardrail-*` services — `api`, `web`,
`ingestion`, `curator`, `processor` — instead of one `guardrail all` process,
plus Pocket ID for OIDC and Caddy as the local HTTPS front door.

Local secrets (SurrealDB/Valkey/Garage passwords, the dev JWK keypair, the
Pocket ID encryption/API keys) aren't committed — generate them once before
the first `up`:

```sh
deploy/generate-secrets.sh
```

It's idempotent: re-running it fills in anything missing without rotating
secrets that other services have already bootstrapped against (the Pocket ID
OIDC client secret, the Garage access key). It writes to `deploy/.env` and
`deploy/_private/`, both gitignored.

The stack builds debug binaries by default:

```sh
docker compose --parallel 1 -f deploy/docker-compose.yml up -d --build
```

### Rehearse the SurrealDB upgrade

Run the migration in its own Compose project before converting an existing
development volume.

```sh
deploy/test-surrealdb-upgrade.sh
```

The rehearsal seeds SurrealDB 3.3.5, converts a stopped copy of its RocksDB
volume to SurrealKV with 4.1.0, restarts 4.1.0 without the migration flag,
applies the schema with SurrealKit 1.0, and verifies that the original
RocksDB volume still opens on 3.3.5. It requires Docker Compose and `jq`.

For an existing development volume, stop the stack and take a cold volume
backup first. Convert the database before starting services that depend on
it. The conversion retains the existing datastore directory in the volume.

```sh
SURREAL_EXPERIMENTAL_UPGRADE_FROM_3X=true \
  docker compose -f deploy/docker-compose.yml up -d --wait surrealdb
docker compose -f deploy/docker-compose.yml up -d --wait --force-recreate surrealdb
docker compose --parallel 1 -f deploy/docker-compose.yml up -d --build
```

If you previously ran SurrealKit's seed command with the single-file seed,
update its recorded path from `database/seed.surql` to `seed/000_init.surql`
before explicitly running `surrealkit seed` again. The Compose schema
service runs setup and sync.

### Maxperf builds

To build the Rust services in the compose containers with the local maxperf
profile, pass the optional env file:

```sh
docker compose --env-file deploy/docker-compose.maxperf.vars \
  --parallel 1 -f deploy/docker-compose.yml up -d --build
```

That env file sets `--profile maxperf`, copies binaries from
`target/maxperf/`, and enables `-C target-cpu=native` for the local Docker
builder. For a portable optimized compose build, override the Rust flags:

```sh
GUARDRAIL_CARGO_BUILD_RUSTFLAGS='' \
  docker compose --env-file deploy/docker-compose.maxperf.vars \
  --parallel 1 -f deploy/docker-compose.yml up -d --build
```

### Remote Podman

The stack supports `podman compose` from a remote client, including macOS.
Select a default Podman connection and use the Docker Compose provider. The
engine host needs a running Podman API socket; for SSH connections, its
non-interactive SSH environment must also provide `docker system dial-stdio`
through Podman's Docker CLI compatibility package or a `docker` symlink to
Podman. No Docker daemon is required.

Keep the deployment files, generated secrets, and UI source on the engine
host. In the **gitignored `deploy/.env`**, put the same credentials
as that deployment's `deploy/.env`, then append the settings from
`deploy/podman-compose.env.example`. Set `GUARDRAIL_DEPLOY_DIR` and
`GUARDRAIL_UI_DIR` to their absolute paths on the engine host. Connection names,
hostnames, and actual paths belong in local configuration, not tracked files.
The secret generator preserves these Compose settings on subsequent runs.

To also run from the repository root, create a gitignored root `.env` containing
only this entry point; Compose loads the remaining settings from `deploy/.env`:

```dotenv
COMPOSE_FILE=deploy/docker-compose.yml:deploy/podman-compose.yml
```

From either the repository root or `deploy/`:

```sh
podman compose up -d --build
podman compose ps
podman compose logs -f
podman compose down
```

Compose sends build contexts from the client checkout to the engine. Bind
mounts still read files on the engine host, so update that copy when changing
mounted configuration, setup scripts, or UI source. Named volumes and remote
secrets are retained across `down`; `down -v` deletes the named volumes.

The Podman overlay supplies rootless UID mappings and permits the unprivileged
HTTP services to listen on port 80. Without the path overrides, the standard
Compose file retains its original relative bind mounts for local Docker use.

## Web UI

The SvelteKit UI under `src/web/ui/` talks to the backend through
`GUARDRAIL_API_URL`.

End-to-end path: SurrealDB holds the data, the Rust server queries it, and
the UI talks to the server.

One-time setup (schema + seed):

```sh
# with the SURREALDB_* environment above set
surrealkit setup
surrealkit sync --fail-fast

# import the mock data set (idempotent; clears the data tables first)
cargo run -p web --bin import_mock
#   flags: --host --user --pass --ns --db --seed <path>
```

Then run the stack:

```sh
# terminal 1
cargo run -p web --bin db_server
# listens on http://127.0.0.1:4500/api/v1
# env overrides: GUARDRAIL_DB_HOST / USER / PASS / NS / NAME, GUARDRAIL_API_ADDR

# terminal 2
cd src/web/ui
GUARDRAIL_API_URL=http://127.0.0.1:4500/api/v1 bun run dev
```

Key files:

- `src/web/server/src/db_api.rs` — REST handlers, SurrealDB queries
- `src/web/server/src/bin/import_mock.rs` — seed importer
- `src/web/server/src/bin/db_server.rs` — standalone wrapper
- `src/web/server/mock/seed.json` — source of truth for mock data

Use locally generated credentials for the [manual upload examples](#manual-uploads).

The full `web` binary (`cargo run -p web`) also mounts `/api/v1` against
the configured SurrealDB, but it expects the rest of the production
stack (settings, TLS, OIDC, WebAuthn, sessions). `db_server` is the
lightweight dev path.

Schema notes: crash detail lives on `crashes.report` (FLEXIBLE object);
`crash_groups` carries only fingerprint + signal + count + status +
aggregations. Groups and crashes use stable string record ids
(`crash_groups:⟨GR-####⟩`, `crashes:⟨CR-####-###⟩`); the API strips the
table prefix before returning to the UI. User notes and system
annotations share the `annotations` table, discriminated by `source`
(`submission` | `script` | `user`).

## Pocket ID Local Dev

`deploy/docker-compose.yml` now includes a local Pocket ID service, a small Caddy reverse proxy for HTTPS, and a one-shot bootstrap container.
The Pocket ID service is configured directly from compose environment variables for local development.

Bring the local stack up with:

```sh
docker compose --parallel 1 -f deploy/docker-compose.yml up -d
```

On first start, Pocket ID boots with a static admin API key and token-based user signups enabled.
The `pocket-id-setup` container then uses that API key to:

- create the initial `admin` account if it does not exist
- generate a one-time admin login code
- create or update a `Guardrail` confidential OIDC client
- generate the Guardrail client secret
- write local connection details for both Guardrail and the Pocket ID admin login

The generated Guardrail OIDC client uses:

- callback URL: `https://guardrail.home.krandor.org:4433/auth/oidc/callback`
- logout URL: `https://guardrail.home.krandor.org:4433/`
- launch URL: `https://guardrail.home.krandor.org:4433/`

No Pocket ID admin UI setup is required for the local test stack.
The browser-facing URL is `https://guardrail.home.krandor.org:1443`, proxied to Pocket ID by Caddy.

Generated artifacts are written under `deploy/_private/pocket-id/`:

- `guardrail-oidc.env`: generic `GUARDRAIL_AUTH_OIDC_*` issuer, client id, and client secret values for Guardrail
- `admin-login.env`: admin id, username, and a one-time login URL

### Getting an Admin Login Code

The bootstrap container writes a ready-to-use login URL to `deploy/_private/pocket-id/admin-login.env` on every startup:

```sh
cat deploy/_private/pocket-id/admin-login.env
# POCKET_ID_ADMIN_LOGIN_URL=https://guardrail.home.krandor.org:1443/lc/<token>
```

Open the `POCKET_ID_ADMIN_LOGIN_URL` value in a browser to log in as admin without a passkey.

To refresh the login code, re-run the setup container (safe to repeat; it reuses the existing OIDC client secret):

```sh
docker compose -f deploy/docker-compose.yml run --rm pocket-id-setup
cat deploy/_private/pocket-id/admin-login.env
```

To generate a token manually:

```sh
docker compose -f deploy/docker-compose.yml exec pocket-id /app/pocket-id one-time-access-token <username or email>
```

### Getting an Admin Login Code on Kubernetes

**Development** (namespace `guardrail`):

```sh
kubectl exec -n guardrail deployment/pocket-id -- /app/pocket-id one-time-access-token <username or email>
```

**Production**: substitute `guardrail` for the namespace.

Export the generated OIDC settings before starting the Rust web server:

```sh
set -a
source deploy/_private/pocket-id/guardrail-oidc.env
set +a
```

The local Pocket ID config also sets `ALLOW_USER_SIGNUPS=withToken`, so invite-style signup links are available without any extra UI configuration.
Because Caddy uses a local development certificate, your browser or local OIDC client may require you to trust Caddy's local CA before `https://guardrail.home.krandor.org:1443` is accepted cleanly.

## Command-Line Tool

`/app/guardrailctl` connects directly to SurrealDB using the configured database
credentials for most commands. The `user` subcommand is the exception: it calls
the Pocket ID API using the `provisioner.pocket_id` settings. The command shape is:

```sh
guardrailctl <invite|token|product|user> <list|create|remove|...>
```

Create an initial admin invitation from the running compose stack:

```sh
docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config invite create --admin
```

For a product-scoped invitation:

```sh
docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config invite create --grant '<product-id>:maintainer'
```

To create an API token with the `invitation-create` entitlement:

```sh
docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config token create --entitlement invitation-create
```

The invite command can also create that token alongside the invite:

```sh
docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config invite create --admin --create-api-key
```

The same executable can be used through Kubernetes by executing it in a pod
that has the Guardrail config mounted. The examples below assume the web
deployment is named `guardrail-web` and config is mounted at `/config`.

```sh
kubectl exec deploy/guardrail-web -- \
  /app/guardrailctl -C /config invite create --admin
```

Use `-n <namespace>` when Guardrail is not running in your current namespace:

```sh
kubectl exec -n guardrail deploy/guardrail-web -- \
  /app/guardrailctl -C /config invite create --admin
```

For a multi-container pod, add `-c <container-name>`:

```sh
kubectl exec -n guardrail deploy/guardrail-web -c web -- \
  /app/guardrailctl -C /config invite list
```

Common Kubernetes commands:

```sh
kubectl exec -n guardrail deploy/guardrail-web -- \
  /app/guardrailctl -C /config token create --entitlement invitation-create

kubectl exec -n guardrail deploy/guardrail-web -- \
  /app/guardrailctl -C /config product list

kubectl exec -n guardrail deploy/guardrail-web -- \
  /app/guardrailctl -C /config invite remove '<invite-id>'
```

For scripting, pass `--json` before the resource command:

```sh
kubectl exec -n guardrail deploy/guardrail-web -- \
  /app/guardrailctl -C /config --json invite list
```

Useful inspection and cleanup commands:

```sh
docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config invite list

docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config token list

docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config product list
```

Create a product directly in the database:

```sh
docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config product create --name Workrave --public
```

Remove or revoke records by id:

```sh
docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config invite remove '<invite-id>'

docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config token revoke '<token-id>'

docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config product remove '<product-id>'
```

Add `--json` to any command for machine-readable output.

### Managing Pocket ID admin status

The `user` subcommand talks directly to the Pocket ID API (not SurrealDB).
It requires `provisioner.pocket_id` to be configured in the settings.

List all Pocket ID users and their current admin status:

```sh
kubectl exec -n guardrail deploy/guardrail-web -- \
  /app/guardrailctl -C /config user list
```

Grant admin to an existing user (accepts username, email, or Pocket ID user ID):

```sh
kubectl exec -n guardrail deploy/guardrail-web -- \
  /app/guardrailctl -C /config user set-admin rob.caelers@gmail.com
```

Remove admin from a user:

```sh
kubectl exec -n guardrail deploy/guardrail-web -- \
  /app/guardrailctl -C /config user unset-admin rob.caelers@gmail.com
```

Both `set-admin` and `unset-admin` are idempotent — they succeed without error
if the user already has (or already lacks) the requested status.

The same commands work against the local compose stack:

```sh
docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config user list

docker compose -f deploy/docker-compose.yml exec guardrail-web \
  /app/guardrailctl -C /config user set-admin admin
```

## Manual Uploads

Set `GUARDRAIL_PRODUCT_TOKEN` to the local product token. For the symbols
upload, set `GUARDRAIL_SYMBOLS_TOKEN` to a local API token with the
`symbol-upload` entitlement for that product.

Upload a test minidump to the local ingestion service:

```sh
curl -vv -X POST "localhost:8083/api/minidump/${GUARDRAIL_PRODUCT_TOKEN}/upload" \
  --insecure \
  -F"upload_file_minidump=@dev/6fda4029-be94-43ea-90b6-32fe2a78074a.dmp;type=application/octet-stream" \
  -F"product=workrave;type=text/plain" \
  -F"version=1.11;type=text/plain" \
  -F"channel=rc;type=text/plain" \
  -F"commit=x;type=text/plain" \
  -F"build_id=x;type=text/plain"
```

Upload test symbols to the local API service:

```sh
curl -X POST "localhost:8080/api/symbols/${GUARDRAIL_PRODUCT_TOKEN}/upload" \
  --insecure \
  -H "Authorization: Bearer ${GUARDRAIL_SYMBOLS_TOKEN}" \
  -Fupload_file_symbols=@dev/crash.sym \
  -Fproduct=Workrave \
  -Fversion=1.11.0.rc.4 \
  -Fchannel=rc \
  -Fcommit=0059ba745f1648d54848e75075cccbe954a8d8f6 \
  -Fbuild_id=1
```

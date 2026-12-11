# homelab-dev

Interactive CLI that provisions a per-project stack on the homelab
dev server: docker compose files, edge nginx vhost, database, and a
bucket-scoped RustFS (S3) key — the automated version of
`~/docker/docker/laravel/instruction.md`. Laravel projects get the full
treatment; Next.js projects get a minimal stack (templates + edge vhosts +
.env, no database/S3); standalone apps (Blinko, etc.) reuse their own
docker-compose.yml.

## What it does

Run it from inside an existing project (`laravel new` / `create-next-app`
first, or a folder with the app's own `docker-compose.yml` for standalone
apps). The stack is detected from the project layout — `artisan` means
Laravel, `next.config.*` or a `package.json` depending on `next` means
Next.js, a `docker-compose.yml`/`compose.yml` (and nothing else matched)
means Standalone — and `--next` / `--laravel` / `--standalone` override
it. It prompts for the project name (defaults to the folder name), the
database flavor (Laravel only: MariaDB / PostgreSQL) and the two published
ports (standalone: no port prompts — ports come from the compose file),
then:

- Picks free host ports in **9100–9999**, showing the **5 nearest available**
  for `APP_PORT` and the dev-server port (`VITE_PORT` for Laravel,
  `APP_DEV_PORT` for Next.js); press Enter to take the first one. A
  project's own ports are offered back on re-runs — **kept even when they
  lie outside 9100–9999** (a manually provisioned project on 3000 stays on
  3000) — and ports claimed by other projects (running or stopped) are
  never handed out.
- Copies the stack templates from `~/docker/docker/<laravel|nextjs>/`:
  compose file always, plus `nginx/` + `php/` for Laravel or the
  `Dockerfile` for Next.js.

### Laravel-specific steps

- Creates the database + `<dbname>_user` by driving
  `~/docker/services/create-<flavor>-db.sh` non-interactively; the
  generated password is captured (never echoed) and written to `.env`.
- Creates the RustFS bucket named after the project, a per-project S3 user
  with random 64-hex keys, and a **bucket-scoped** policy (`s3:*` on that
  bucket only) — driven with `mc`, which the tool downloads to
  `~/.local/bin` on first use (with confirmation).
- Rewrites the project `.env` with the Laravel key set (DB, redis,
  mailpit, S3, Vite): every key it owns is **replaced in place** and later
  duplicates are removed (phpdotenv is immutable — first occurrence wins,
  so the append-style footgun is fixed), with a backup in `.env.bak`.
  `REDIS_PASSWORD` comes from `~/docker/.env`;
  `REDIS_PREFIX`/bucket/db names are derived from the project name.
  `UID`/`GID` are pinned to the invoking user so the unprivileged compose
  stack matches file ownership (a shell's `UID`/`GID` are not exported,
  so compose would otherwise silently fall back to 1000:1000);
  `VITE_DEV_SERVER_URL` is derived from `VITE_PORT`.
- Writes `/etc/nginx/sites-available/<name>.amolw.fyi.conf` (HTTP redirect,
  HTTPS reverse proxy to `127.0.0.1:APP_PORT`, Vite dev-server location on
  `VITE_PORT`), enables it, runs `nginx -t` and reloads nginx (sudo).
- Runs `docker compose up -d --build`, `php artisan config:clear`, and a
  final `curl` check against `https://<name>.amolw.fyi`.

### Next.js-specific steps

- Rewrites the project `.env` with the **minimal** key set: `UID`, `GID`,
  `APP_PORT`, `APP_DEV_PORT`, `APP_URL`, `NEXT_TELEMETRY_DISABLED` — no
  database, redis, mailpit or S3 provisioning (Next.js apps bring their
  own persistence). Same in-place upsert + `.env.bak` backup as Laravel.
- Writes **two** edge vhosts and enables both:
  `<name>.amolw.fyi` → `127.0.0.1:APP_PORT` (prod `web` container,
  `proxy_buffering off` so RSC streaming works) and
  `<name>-dev.amolw.fyi` → `127.0.0.1:APP_DEV_PORT` (`dev` compose
  profile, with the websocket upgrade headers Turbopack HMR needs),
  then `nginx -t` + reload (sudo).
- Runs `docker compose up -d --build` (the `dev` service is
  profile-gated) and a final `curl` check against `https://<name>.amolw.fyi`.

### Standalone-app steps

For apps that ship as a docker image with their own compose file (Blinko,
etc.) — no source tree, no build:

- **No port prompts**: the compose file's `ports:` entries are read
  (serde_yaml, string/number/map forms). Each host port is kept when free;
  a taken port is silently remapped to the nearest free port in
  9100–9999. The compose file is rewritten in place (backup at
  `docker-compose.yml.bak`) with every mapping pinned to
  `127.0.0.1:<host>:<container>` — nothing is ever exposed publicly
  except through the edge vhost. Re-runs resolve to the same ports
  (idempotent); variable host ports (`${PORT}`) are left untouched.
- Rewrites the project `.env` with the minimal key set (`UID`, `GID`,
  `APP_PORT`, `APP_URL`) — the app's own env stays in the compose file
  the user brought. The `APP_PORT` claim in `.env` is what sibling
  projects' port scanning sees, so resolved ports are never handed out
  twice.
- Writes one edge vhost (the Next.js prod shape — reverse proxy,
  `proxy_buffering off`, 300s read timeout) for `<name>.amolw.fyi` →
  the first resolved compose port, then `nginx -t` + reload (sudo).
- Runs `docker compose up -d` — with `--build` only when the compose
  file carries a `build:` section — and a final `curl` check against
  `https://<name>.amolw.fyi`.

All stacks: failures don't abort the run — all steps execute and a summary
of failed steps (with their captured output) is shown at the end. Every
step is idempotent, so fixing a failure and re-running is safe.
Long-running steps (`docker compose up` / image pulls / builds / composer
installs) stream their output live to the terminal (dimmed, indented) —
secrets are masked there too, and a failure still repeats the last 40
lines in the summary.

The domain is fixed: `<name>.amolw.fyi` (wildcard DNS + wildcard Let's
Encrypt cert already exist on the edge). No certificates are managed here —
see `~/docker` `install.sh tls`.

App-code tweaks are automated as idempotent file patches (each backed up to
`<file>.bak` before the first change; re-runs are no-ops):

- Next.js: `output: "standalone"` + `allowedDevOrigins` in `next.config.*`,
  and the `dev` / `dev:server` / `dev:logs` / `dev:down` scripts in
  `package.json` (the container CMD runs `dev:server`, the host `dev`
  orchestrates compose — they must stay distinct, see the stack Dockerfile).
- Laravel: the HMR `server` block in `vite.config.js` (extends an existing
  `server:` block when present; Vite ≥ 8 emits `ws` instead of `hmr`),
  `$middleware->trustProxies(at: '*')` in `bootstrap/app.php`,
  `composer require league/flysystem-aws-s3-v3` inside the app container
  (only when `composer.json` lacks it), and a fixup that hands root-owned
  `storage` / `bootstrap/cache` / `node_modules` / `public` files back to
  the stack user.

When a file's shape doesn't match the known anchors, the tweak is skipped
and reported under "Manual follow-ups" with the reason.

## Usage

```bash
cd ~/personal/<project>     # a Laravel/Next.js project or a standalone app folder
homelab-dev                 # interactive prompts, dry run
homelab-dev -y              # interactive prompts, execute
homelab-dev <name>          # non-interactive defaults, dry run
homelab-dev <name> -y       # non-interactive, execute
homelab-dev <name> --pgsql -y   # same, with PostgreSQL (Laravel only)
homelab-dev <name> --next -y    # force the Next.js stack
homelab-dev --standalone -y     # force the standalone (own compose) stack
```

Non-interactive defaults: MariaDB for Laravel; the project's current ports
if still free (any range), otherwise the nearest free ports. Standalone
stacks never prompt for ports (the compose file is the source of truth).

Options:

| Flag             | Effect                                            |
| ---------------- | ------------------------------------------------- |
| `-y`, `--yes`    | Execute instead of printing a dry run             |
| `--pgsql`        | PostgreSQL stack (non-interactive Laravel only)   |
| `--next`         | Force the Next.js stack (overrides detection)     |
| `--laravel`      | Force the Laravel stack (overrides detection)     |
| `--standalone`   | Force the standalone stack (overrides detection)  |

Prerequisites: the shared infra from `~/docker` (`install.sh services` +
the `dev` docker network) for Laravel, sudo rights for the nginx steps, and
`curl`. The `mc` client is downloaded on first use when missing (Laravel
only). Next.js stacks need `~/docker/docker/nextjs/` (`docker-compose.yml`,
`Dockerfile`) and only require docker itself. Standalone stacks need the
app's own compose file in the project dir (`docker-compose.yml` /
`compose.yml`) and only require docker itself.

## Port selection

Free = not a live TCP listener, not published by any container, and not
claimed as `APP_PORT`/`VITE_PORT`/`APP_DEV_PORT` in any `~/personal/*/.env`.
The prompt lists the 5 free ports closest to 9100 with the cursor on the
first (Enter = default); on a re-run the cursor starts on the project's own
port when it is still free, so ports stay stable — and an own port outside
9100–9999 is offered back first rather than being silently reassigned.

Standalone stacks skip the prompt entirely: the compose file's host ports
resolve as-is (free) or remap to the nearest free port in 9100–9999, and
the resolved `APP_PORT` is written to the project `.env` so the claim is
visible to sibling scans on the next run.

## Secrets

- The database password is generated by the helper script and captured
  straight into `.env` — never printed by this tool (the script prints it
  once when run manually).
- RustFS root credentials (from `~/docker/.env`) are used only to create
  the bucket/user and are masked in every rendered command.
- Per-project S3 keys are random 64-hex, valid only for the project bucket.
- Dry runs show `<generated at run>` / `<from ~/docker/.env>` placeholders
  instead of real values.

## Build & install

```bash
cargo build --release
install -Dm755 target/release/homelab-dev ~/.local/bin/homelab-dev   # no sudo
# or, system-wide like homelab-domain:
sudo install -m755 target/release/homelab-dev /usr/local/bin/homelab-dev
```

## Development

```bash
cargo build
cargo test
cargo clippy --all-targets
```

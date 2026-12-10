use crate::config::{Answers, Stack};
use crate::rustfs;

/// One shell command, with optional stdin payload, working dir, env and a
/// sudo marker.
#[derive(Debug, Clone)]
pub struct Step {
    pub description: String,
    pub icon: &'static str,
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Option<String>,
    /// Wrap the command in sudo (privileged steps only).
    pub sudo: bool,
    /// Working directory for the command.
    pub cwd: Option<String>,
    /// Extra environment for the command.
    pub env: Vec<(String, String)>,
}

impl Step {
    fn plain(description: &str, icon: &'static str, program: &str, args: Vec<String>) -> Self {
        Step {
            description: description.to_string(),
            icon,
            program: program.to_string(),
            args,
            stdin: None,
            sudo: false,
            cwd: None,
            env: Vec::new(),
        }
    }

    /// Builder: run the command in a working directory.
    fn with_cwd(mut self, cwd: String) -> Self {
        self.cwd = Some(cwd);
        self
    }
}

/// A planned action. Most of the plan is static shell steps; the dynamic
/// markers carry state (captured credentials, mc bootstrap, .env rewrite).
#[derive(Debug)]
pub enum Action {
    /// Run a fixed shell command.
    Run(Step),
    /// Run the database helper script and capture the generated credentials.
    Db(Step),
    /// Make sure an mc client exists (bootstraps it when missing).
    EnsureMc,
    /// Write the bucket policy JSON to a temp file for
    /// `mc admin policy create` (stdin is not supported).
    PolicyFile { path: String, content: String },
    /// Backup and rewrite the project `.env` with the computed values.
    WriteEnv,
    /// Apply the stack's app-code tweaks (formerly manual follow-ups):
    /// Next.js — next.config.* + package.json dev scripts; Laravel —
    /// vite.config.js HMR block + bootstrap/app.php trustProxies.
    /// Idempotent; each file backed up to `<path>.bak`.
    PatchTweaks,
}

/// The full provisioning plan, in execution order. Laravel stacks get the
/// database + RustFS provisioning (needs `secrets`); Next.js stacks are
/// minimal — templates, edge vhosts, .env, compose up.
pub fn build_plan(a: &Answers, secrets: Option<(&rustfs::RootKeys, &rustfs::Keys)>) -> Vec<Action> {
    let tmp = std::env::temp_dir()
        .display()
        .to_string()
        .trim_end_matches('/')
        .to_string();
    // Isolated mc config so the tool never touches the user's ~/.mc.
    let mc_dir = format!("{tmp}/homelab-dev-mc-{}", std::process::id());
    let policy_path = format!("{tmp}/homelab-dev-policy-{}.json", a.project);
    let mc_env = vec![("MC_CONFIG_DIR".to_string(), mc_dir)];

    let mut plan = Vec::new();

    // Shared infra must be up (Laravel joins the dev network; Next.js is
    // self-contained and only needs docker itself).
    plan.push(Action::Run(match a.stack {
        Stack::Laravel => infra_check_step(a),
        Stack::Nextjs => docker_check_step(),
    }));

    // Stack templates.
    match a.stack {
        Stack::Laravel => {
            plan.push(Action::Run(Step::plain(
                &format!(
                    "Copy {} compose file as docker-compose.yml",
                    a.db_flavor().label()
                ),
                "📄",
                "cp",
                vec![
                    format!("{}/{}", a.templates_dir(), a.db_flavor().compose_file()),
                    format!("{}/docker-compose.yml", a.project_dir),
                ],
            )));
            plan.push(Action::Run(Step::plain(
                "Copy nginx/ and php/ stack templates",
                "📁",
                "cp",
                vec![
                    "-r".into(),
                    format!("{}/nginx", a.templates_dir()),
                    format!("{}/php", a.templates_dir()),
                    a.project_dir.clone(),
                ],
            )));
        }
        Stack::Nextjs => {
            plan.push(Action::Run(Step::plain(
                "Copy Next.js compose file and Dockerfile",
                "📁",
                "cp",
                vec![
                    format!("{}/docker-compose.yml", a.templates_dir()),
                    format!("{}/Dockerfile", a.templates_dir()),
                    a.project_dir.clone(),
                ],
            )));
        }
    }

    // App-code tweaks (output/allowedDevOrigins + dev scripts, Vite HMR
    // block, trustProxies) land before anything builds or boots: the
    // Next.js builder needs `output: "standalone"` and the dev container
    // needs the `dev:server` script.
    plan.push(Action::PatchTweaks);

    // Database + user via the existing helper script (single source of
    // truth); its output is captured to fill .env.
    if a.stack == Stack::Laravel {
        plan.push(Action::Db(Step::plain(
            &format!(
                "Create {} database + user {}",
                a.db_flavor().label(),
                a.dbname()
            ),
            "🗃️",
            "bash",
            vec![a.script_path(), a.dbname()],
        )));
    }

    // RustFS: bucket + bucket-scoped user, driven with mc.
    if a.stack == Stack::Laravel {
        let (root, aws) = secrets.expect("Laravel stacks need RustFS credentials");
        plan.push(Action::EnsureMc);
        plan.push(Action::PolicyFile {
            path: policy_path.clone(),
            content: rustfs::bucket_policy(&a.bucket()),
        });
        plan.push(Action::Run(Step {
            description: "Register mc alias for the shared RustFS".into(),
            icon: "🪣",
            program: "mc".into(),
            args: vec![
                "alias".into(),
                "set".into(),
                "homelab-dev".into(),
                "http://127.0.0.1:9000".into(),
                root.access.clone(),
                root.secret.clone(),
            ],
            stdin: None,
            sudo: false,
            cwd: None,
            env: mc_env.clone(),
        }));
        plan.push(Action::Run(Step {
            description: format!("Create bucket {} (idempotent)", a.bucket()),
            icon: "🪣",
            program: "mc".into(),
            args: vec![
                "mb".into(),
                "--ignore-existing".into(),
                format!("homelab-dev/{}", a.bucket()),
            ],
            stdin: None,
            sudo: false,
            cwd: None,
            env: mc_env.clone(),
        }));
        plan.push(Action::Run(Step {
            description: format!("Create bucket-scoped policy {}", a.bucket_policy()),
            icon: "🔐",
            program: "mc".into(),
            args: vec![
                "admin".into(),
                "policy".into(),
                "create".into(),
                "homelab-dev".into(),
                a.bucket_policy(),
                policy_path,
            ],
            stdin: None,
            sudo: false,
            cwd: None,
            env: mc_env.clone(),
        }));
        plan.push(Action::Run(Step {
            description: "Create the project S3 user with generated 64-hex keys".into(),
            icon: "🔑",
            program: "mc".into(),
            args: vec![
                "admin".into(),
                "user".into(),
                "add".into(),
                "homelab-dev".into(),
                aws.access.clone(),
                aws.secret.clone(),
            ],
            stdin: None,
            sudo: false,
            cwd: None,
            env: mc_env.clone(),
        }));
        plan.push(Action::Run(Step {
            description: format!("Attach policy {} to the project user", a.bucket_policy()),
            icon: "🔗",
            program: "mc".into(),
            args: vec![
                "admin".into(),
                "policy".into(),
                "attach".into(),
                "homelab-dev".into(),
                a.bucket_policy(),
                "--user".into(),
                aws.access.clone(),
            ],
            stdin: None,
            sudo: false,
            cwd: None,
            env: mc_env,
        }));
    }

    // .env rewrite happens after credentials exist, before the stack boots
    // (compose reads .env).
    plan.push(Action::WriteEnv);

    // Edge nginx vhost(s) -> 127.0.0.1 published ports. Next.js gets two:
    // prod and dev (the dev vhost carries the Turbopack HMR websocket
    // headers).
    let vhosts: Vec<(String, String)> = match a.stack {
        Stack::Laravel => vec![(a.vhost_path(), vhost_conf(a))],
        Stack::Nextjs => vec![
            (a.vhost_path(), vhost_prod_conf(a)),
            (a.vhost_dev_path(), vhost_dev_conf(a)),
        ],
    };
    for (path, conf) in &vhosts {
        plan.push(Action::Run(Step {
            description: format!("Write edge nginx vhost {path}"),
            icon: "⚙️",
            program: "tee".into(),
            args: vec![path.clone()],
            stdin: Some(conf.clone()),
            sudo: true,
            cwd: None,
            env: Vec::new(),
        }));
    }
    for (path, _) in &vhosts {
        plan.push(Action::Run(Step {
            description: "Enable site".into(),
            icon: "🔗",
            program: "ln".into(),
            args: vec![
                "-sfn".into(),
                path.to_string(),
                "/etc/nginx/sites-enabled/".into(),
            ],
            stdin: None,
            sudo: true,
            cwd: None,
            env: Vec::new(),
        }));
    }
    plan.push(Action::Run(Step {
        description: "Test nginx configuration".into(),
        icon: "🧪",
        program: "nginx".into(),
        args: vec!["-t".into()],
        stdin: None,
        sudo: true,
        cwd: None,
        env: Vec::new(),
    }));
    plan.push(Action::Run(Step {
        description: "Reload nginx".into(),
        icon: "🔄",
        program: "systemctl".into(),
        args: vec!["reload".into(), "nginx".into()],
        stdin: None,
        sudo: true,
        cwd: None,
        env: Vec::new(),
    }));

    // Bring the stack up and finish.
    plan.push(Action::Run(Step {
        description: "Build and start the stack".into(),
        icon: "🚀",
        program: "docker".into(),
        args: vec!["compose".into(), "up".into(), "-d".into(), "--build".into()],
        stdin: None,
        sudo: false,
        cwd: Some(a.project_dir.clone()),
        env: Vec::new(),
    }));
    if a.stack == Stack::Laravel {
        plan.push(Action::Run(Step {
            description: "Clear Laravel config cache".into(),
            icon: "🧹",
            program: "docker".into(),
            args: vec![
                "compose".into(),
                "exec".into(),
                "-T".into(),
                "app".into(),
                "php".into(),
                "artisan".into(),
                "config:clear".into(),
            ],
            stdin: None,
            sudo: false,
            cwd: Some(a.project_dir.clone()),
            env: Vec::new(),
        }));

        // FILESYSTEM_DISK=s3 needs the flysystem S3 adapter; only installed
        // when composer.json does not already require it (re-runs skip this).
        let composer =
            std::fs::read_to_string(format!("{}/composer.json", a.project_dir)).unwrap_or_default();
        if !composer.contains("league/flysystem-aws-s3-v3") {
            plan.push(Action::Run(
                Step::plain(
                    "Install the S3 flysystem adapter (composer)",
                    "📦",
                    "docker",
                    vec![
                        "compose".into(),
                        "exec".into(),
                        "-T".into(),
                        "app".into(),
                        "composer".into(),
                        "require".into(),
                        "league/flysystem-aws-s3-v3".into(),
                        "--no-interaction".into(),
                    ],
                )
                .with_cwd(a.project_dir.clone()),
            ));
        }

        // A prior root-run leaves storage/cache/node_modules root-owned and
        // the unprivileged stack then fails to write. No-op when everything
        // is already owned by the stack user.
        let (uid, gid) = host_uid_gid();
        let fix = format!(
            "find storage bootstrap/cache node_modules public -user 0 2>/dev/null | head -n 1 \
             | grep -q . && chown -R {uid}:{gid} storage bootstrap/cache node_modules public package-lock.json \
             || true"
        );
        plan.push(Action::Run(
            Step::plain(
                "Hand root-owned files back to the stack user (when any)",
                "🔧",
                "docker",
                vec![
                    "compose".into(),
                    "run".into(),
                    "--rm".into(),
                    "--no-deps".into(),
                    "-u".into(),
                    "root".into(),
                    "--entrypoint".into(),
                    "sh".into(),
                    "node".into(),
                    "-c".into(),
                    fix,
                ],
            )
            .with_cwd(a.project_dir.clone()),
        ));
    }
    plan.push(Action::Run(Step::plain(
        &format!("Verify {} (expect 200)", a.app_url()),
        "✅",
        "curl",
        vec![
            "-s".into(),
            "-o".into(),
            "/dev/null".into(),
            "-w".into(),
            "%{http_code}\\n".into(),
            a.app_url(),
        ],
    )));

    plan
}

/// Light check for self-contained stacks: docker itself must work.
fn docker_check_step() -> Step {
    Step::plain(
        "Check docker is usable",
        "🩺",
        "docker",
        vec!["ps".into(), "--format".into(), "{{.Names}}".into()],
    )
}

/// Fail early when the shared infra the stack depends on is not up.
fn infra_check_step(a: &Answers) -> Step {
    let db_container = match a.db_flavor() {
        crate::config::DbFlavor::MariaDb => "mariadb",
        crate::config::DbFlavor::Postgres => "postgres",
    };
    let script = [
        "set -e",
        "docker network inspect dev >/dev/null",
        &format!("for c in {db_container} redis mailpit rustfs; do"),
        "  docker ps --format '{{.Names}}' | grep -qx \"$c\" || { echo \"container $c is not running\"; exit 1; }",
        "done",
        "echo infra ok",
    ]
    .join("\n");
    Step::plain(
        "Check shared infra (dev network, containers)",
        "🩺",
        "sh",
        vec!["-c".into(), script],
    )
}

/// Edge nginx vhost for the project: HTTP redirect + HTTPS reverse proxy to
/// the published compose ports, with the Vite dev-server location block.
pub fn vhost_conf(a: &Answers) -> String {
    let tpl = r#"server {
    listen 100.100.249.0:80;
    server_name __FQN__;
    return 301 https://$host$request_uri;
}

server {
    listen 100.100.249.0:443 ssl http2;
    server_name __FQN__;

    include snippets/edge-ssl.conf;

    # Vite dev server: assets + HMR websocket on the same origin. Only used while
    # public/hot exists; port must match VITE_PORT in the project .env.
    location ~ ^/(?:@vite|@id|@fs|@laravel-vite|__laravel_vite_plugin__|__vite_hmr|node_modules|resources)(?:/|$) {
        proxy_pass http://127.0.0.1:__VITE_PORT__;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_read_timeout 300s;
    }

    location / {
        proxy_pass http://127.0.0.1:__APP_PORT__;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-Host $host;
    }

    access_log /var/log/nginx/__FQN__.access.log;
    error_log  /var/log/nginx/__FQN__.error.log;
}
"#;
    tpl.replace("__FQN__", &a.fqn())
        .replace("__APP_PORT__", &a.app_port.to_string())
        .replace("__VITE_PORT__", &a.dev_port.to_string())
}

/// Edge nginx vhost for a Next.js prod stack: HTTP redirect + HTTPS reverse
/// proxy to the published `web` container port. RSC streaming / Suspense /
/// PPR must not be buffered.
pub fn vhost_prod_conf(a: &Answers) -> String {
    let tpl = r#"server {
    listen 100.100.249.0:80;
    server_name __FQN__;
    return 301 https://$host$request_uri;
}

server {
    listen 100.100.249.0:443 ssl http2;
    server_name __FQN__;

    include snippets/edge-ssl.conf;

    location / {
        proxy_pass http://127.0.0.1:__APP_PORT__;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-Host $host;
        # RSC streaming / Suspense / PPR must not be buffered.
        proxy_buffering off;
        # Server Actions can run long.
        proxy_read_timeout 300s;
    }

    access_log /var/log/nginx/__FQN__.access.log;
    error_log  /var/log/nginx/__FQN__.error.log;
}
"#;
    tpl.replace("__FQN__", &a.fqn())
        .replace("__APP_PORT__", &a.app_port.to_string())
}

/// Edge nginx vhost for a Next.js dev stack (`dev` compose profile):
/// same proxy pattern as prod, targeting the dev port, plus the websocket
/// upgrade headers Turbopack HMR needs — without them the upgrade
/// handshake fails and hot reload breaks.
pub fn vhost_dev_conf(a: &Answers) -> String {
    let tpl = r#"server {
    listen 100.100.249.0:80;
    server_name __DEV_FQN__;
    return 301 https://$host$request_uri;
}

server {
    listen 100.100.249.0:443 ssl http2;
    server_name __DEV_FQN__;

    include snippets/edge-ssl.conf;

    location / {
        proxy_pass http://127.0.0.1:__DEV_PORT__;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-Host $host;
        # Turbopack HMR runs a websocket on the same origin — without
        # these the upgrade handshake fails and hot reload breaks.
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_buffering off;
        proxy_read_timeout 300s;
    }

    access_log /var/log/nginx/__DEV_FQN__.access.log;
    error_log  /var/log/nginx/__DEV_FQN__.error.log;
}
"#;
    tpl.replace("__DEV_FQN__", &a.dev_fqn())
        .replace("__DEV_PORT__", &a.dev_port.to_string())
}

/// Host uid/gid of the running process. The stack templates run every
/// service as `${UID:-1000}:${GID:-1000}`; compose interpolates from the
/// project `.env` (the shell's UID/GID are not exported), so the tool pins
/// them to the invoking user. Falls back to the compose defaults.
fn host_uid_gid() -> (u32, u32) {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata("/proc/self") {
        Ok(md) => (md.uid(), md.gid()),
        Err(_) => (1000, 1000),
    }
}

/// The .env keys this tool owns, with the values filled in at call time,
/// selected by stack. The database password is captured from the script run
/// and the AWS keys are generated (Laravel only; the arguments are ignored
/// for Next.js).
///
/// Laravel 11+ reads CACHE_STORE while older apps read CACHE_DRIVER, so both
/// are set. Everything is upserted in place (first occurrence wins), fixing
/// the duplicate-key footgun of appending to a stock .env.
pub fn env_updates(
    a: &Answers,
    db_password: &str,
    aws: &rustfs::Keys,
    redis_password: &str,
) -> Vec<(String, String)> {
    let (uid, gid) = host_uid_gid();
    let mut updates: Vec<(String, String)> = vec![
        // Compose stack user: unprivileged, matching the invoking user's
        // file ownership (see the templates' `user: "${UID:-1000}:..."`).
        ("UID".into(), uid.to_string()),
        ("GID".into(), gid.to_string()),
        ("APP_PORT".into(), a.app_port.to_string()),
        (a.dev_port_key().into(), a.dev_port.to_string()),
        ("APP_URL".into(), a.app_url()),
    ];
    match a.stack {
        Stack::Laravel => updates.extend(laravel_env_updates(a, db_password, aws, redis_password)),
        // Minimal: no database, redis, mailpit or S3 — Next.js apps bring
        // their own persistence. Compose only interpolates the port keys;
        // the rest is documentation for host-side `next` runs.
        Stack::Nextjs => updates.push(("NEXT_TELEMETRY_DISABLED".into(), "1".into())),
    }
    updates
}

/// The Laravel-specific .env keys.
fn laravel_env_updates(
    a: &Answers,
    db_password: &str,
    aws: &rustfs::Keys,
    redis_password: &str,
) -> Vec<(String, String)> {
    let db = a.db_flavor();
    vec![
        ("DB_CONNECTION".into(), db.connection().into()),
        ("DB_HOST".into(), db.host().into()),
        ("DB_PORT".into(), db.port().to_string()),
        ("DB_DATABASE".into(), a.dbname()),
        ("DB_USERNAME".into(), a.db_user()),
        ("DB_PASSWORD".into(), db_password.to_string()),
        // Cache/session/queue on the shared redis.
        ("CACHE_STORE".into(), "redis".into()),
        ("CACHE_DRIVER".into(), "redis".into()),
        ("SESSION_DRIVER".into(), "redis".into()),
        ("SESSION_LIFETIME".into(), "120".into()),
        ("QUEUE_CONNECTION".into(), "redis".into()),
        ("REDIS_CLIENT".into(), "phpredis".into()),
        ("REDIS_HOST".into(), "redis".into()),
        ("REDIS_PORT".into(), "6379".into()),
        ("REDIS_PASSWORD".into(), redis_password.to_string()),
        ("REDIS_PREFIX".into(), a.redis_prefix()),
        // Shared Mailpit on the dev network.
        ("MAIL_MAILER".into(), "smtp".into()),
        ("MAIL_HOST".into(), "mailpit".into()),
        ("MAIL_PORT".into(), "1025".into()),
        ("MAIL_USERNAME".into(), "null".into()),
        ("MAIL_PASSWORD".into(), "null".into()),
        ("MAIL_ENCRYPTION".into(), "null".into()),
        ("MAIL_FROM_ADDRESS".into(), "hello@example.com".into()),
        ("MAIL_FROM_NAME".into(), "${APP_NAME}".into()),
        // Shared RustFS, per-project bucket + scoped keys.
        ("FILESYSTEM_DISK".into(), "s3".into()),
        ("AWS_ACCESS_KEY_ID".into(), aws.access.clone()),
        ("AWS_SECRET_ACCESS_KEY".into(), aws.secret.clone()),
        ("AWS_DEFAULT_REGION".into(), "us-east-1".into()),
        ("AWS_BUCKET".into(), a.bucket()),
        ("AWS_ENDPOINT".into(), "http://rustfs:9000".into()),
        ("AWS_USE_PATH_STYLE_ENDPOINT".into(), "true".into()),
        // Vite dev server (node service) — expanded by phpdotenv on load.
        (
            "VITE_DEV_SERVER_URL".into(),
            "http://localhost:${VITE_PORT}".into(),
        ),
    ]
}

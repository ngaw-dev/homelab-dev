use std::path::Path;

use inquire::validator::{ErrorMessage, Validation};

/// Application stack flavor: selects the templates, the provisioning steps
/// and the .env key set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stack {
    Laravel,
    Nextjs,
    /// A standalone app whose own docker-compose.yml (with an upstream
    /// image) already lives in the project dir — no templates, no build,
    /// ports read from and remapped in the compose file.
    Standalone,
}

impl Stack {
    pub fn label(&self) -> &'static str {
        match self {
            Stack::Laravel => "Laravel",
            Stack::Nextjs => "Next.js",
            Stack::Standalone => "Standalone",
        }
    }

    /// Templates directory under `~/docker/docker`. None for standalone
    /// stacks (the compose file is the app's own).
    pub fn templates_subdir(&self) -> Option<&'static str> {
        match self {
            Stack::Laravel => Some("laravel"),
            Stack::Nextjs => Some("nextjs"),
            Stack::Standalone => None,
        }
    }
}

/// Detect the stack from the project root: `artisan` -> Laravel;
/// `next.config.*` or a package.json depending on `next` -> Next.js;
/// a `docker-compose.yml`/`compose.yml` (and nothing else matched) ->
/// Standalone.
pub fn detect_stack(project_dir: &str) -> Option<Stack> {
    if Path::new(&format!("{project_dir}/artisan")).is_file() {
        return Some(Stack::Laravel);
    }
    for f in [
        "next.config.ts",
        "next.config.mts",
        "next.config.mjs",
        "next.config.js",
    ] {
        if Path::new(&format!("{project_dir}/{f}")).is_file() {
            return Some(Stack::Nextjs);
        }
    }
    if let Ok(pkg) = std::fs::read_to_string(format!("{project_dir}/package.json"))
        && pkg.contains("\"next\"")
    {
        return Some(Stack::Nextjs);
    }
    for f in ["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"] {
        if Path::new(&format!("{project_dir}/{f}")).is_file() {
            return Some(Stack::Standalone);
        }
    }
    None
}

/// Name of the compose file that drives a standalone stack.
pub fn compose_file_name(project_dir: &str) -> Option<String> {
    ["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"]
        .into_iter()
        .map(|f| f.to_string())
        .find(|f| Path::new(&format!("{project_dir}/{f}")).is_file())
}

/// Database backend for the project stack: selects the compose template and
/// the database helper script (Laravel stacks only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbFlavor {
    MariaDb,
    Postgres,
}

impl DbFlavor {
    pub fn label(&self) -> &'static str {
        match self {
            DbFlavor::MariaDb => "MariaDB",
            DbFlavor::Postgres => "PostgreSQL",
        }
    }

    /// Template compose file under `~/docker/docker/laravel`.
    pub fn compose_file(&self) -> &'static str {
        match self {
            DbFlavor::MariaDb => "docker-compose.mariadb.yml",
            DbFlavor::Postgres => "docker-compose.postgres.yml",
        }
    }

    /// Database helper script under `~/docker/services`.
    pub fn create_script(&self) -> &'static str {
        match self {
            DbFlavor::MariaDb => "create-mariadb-db.sh",
            DbFlavor::Postgres => "create-postgres-db.sh",
        }
    }

    /// Laravel `DB_CONNECTION` value.
    pub fn connection(&self) -> &'static str {
        match self {
            DbFlavor::MariaDb => "mysql",
            DbFlavor::Postgres => "pgsql",
        }
    }

    /// Container name on the `dev` network, used as `DB_HOST`.
    pub fn host(&self) -> &'static str {
        match self {
            DbFlavor::MariaDb => "mariadb",
            DbFlavor::Postgres => "postgres",
        }
    }

    /// Database server port inside the network.
    pub fn port(&self) -> u16 {
        match self {
            DbFlavor::MariaDb => 3306,
            DbFlavor::Postgres => 5432,
        }
    }
}

/// Everything the plan is built from.
#[derive(Debug)]
pub struct Answers {
    /// Project name: subdomain label, bucket name, db-name base.
    pub project: String,
    /// Absolute path of the project root the tool was run from.
    pub project_dir: String,
    /// Application stack (Laravel / Next.js / Standalone).
    pub stack: Stack,
    /// Database flavor; `None` for stacks without one (Next.js,
    /// Standalone).
    pub db: Option<DbFlavor>,
    pub app_port: u16,
    /// Dev-server port: Vite for Laravel, `next dev` for Next.js. Unused
    /// for Standalone stacks (no dev server); stored as 0.
    pub dev_port: u16,
    /// Homelab docker repo root (templates, scripts, shared .env).
    pub docker_dir: String,
    /// Host ports unavailable to this project (live listeners, docker
    /// publishes, sibling .env claims) — captured at startup so plan
    /// building can resolve standalone compose ports against it.
    pub taken_ports: Option<std::collections::BTreeSet<u16>>,
}

impl Answers {
    /// The database flavor; panics for stacks that have one and lack it —
    /// only Laravel ever calls this.
    pub fn db_flavor(&self) -> DbFlavor {
        self.db.expect("db flavor only exists for Laravel stacks")
    }

    /// Fully-qualified site name: `<project>.amolw.fyi` (wildcard DNS + cert).
    pub fn fqn(&self) -> String {
        format!("{}.amolw.fyi", self.project)
    }

    pub fn app_url(&self) -> String {
        format!("https://{}", self.fqn())
    }

    /// Fully-qualified dev site: `<project>-dev.amolw.fyi` (Next.js dev
    /// vhost; Laravel serves dev assets from the main domain).
    pub fn dev_fqn(&self) -> String {
        format!("{}-dev.amolw.fyi", self.project)
    }

    pub fn dev_url(&self) -> String {
        format!("https://{}", self.dev_fqn())
    }

    /// .env key carrying the dev-server port for this stack. Unused for
    /// Standalone (no dev server), but a key name is still returned so
    /// shared helpers have something stable to match on.
    pub fn dev_port_key(&self) -> &'static str {
        match self.stack {
            Stack::Laravel => "VITE_PORT",
            Stack::Nextjs => "APP_DEV_PORT",
            Stack::Standalone => "APP_DEV_PORT",
        }
    }

    /// Database name: hyphens map to underscores so it stays SQL- and
    /// script-safe while remaining derived from the project name.
    pub fn dbname(&self) -> String {
        self.project.replace('-', "_")
    }

    pub fn db_user(&self) -> String {
        format!("{}_user", self.dbname())
    }

    /// RustFS bucket, named after the project.
    pub fn bucket(&self) -> String {
        self.project.clone()
    }

    /// Bucket-scoped IAM policy name.
    pub fn bucket_policy(&self) -> String {
        format!("{}-rw", self.project)
    }

    /// Per-project redis key prefix to avoid collisions on the shared redis.
    pub fn redis_prefix(&self) -> String {
        format!("{}_", self.project)
    }

    pub fn vhost_path(&self) -> String {
        format!("/etc/nginx/sites-available/{}.conf", self.fqn())
    }

    /// Edge vhost for the dev server (Next.js stacks only; None for the
    /// others).
    pub fn vhost_dev_path(&self) -> Option<String> {
        (self.stack == Stack::Nextjs)
            .then(|| format!("/etc/nginx/sites-available/{}.conf", self.dev_fqn()))
    }

    pub fn templates_dir(&self) -> Option<String> {
        self.stack
            .templates_subdir()
            .map(|sub| format!("{}/docker/{}", self.docker_dir, sub))
    }

    pub fn script_path(&self) -> Option<String> {
        self.db
            .map(|db| format!("{}/services/{}", self.docker_dir, db.create_script()))
    }

    /// The compose file name driving a standalone stack.
    pub fn compose_file_name(&self) -> Option<String> {
        crate::config::compose_file_name(&self.project_dir)
    }

    /// The absolute compose file path (standalone stacks only).
    pub fn compose_file_path(&self) -> Option<String> {
        self.compose_file_name()
            .map(|f| format!("{}/{}", self.project_dir, f))
    }

    /// True when the standalone compose file carries a `build:` section
    /// (needs `up -d --build` instead of plain `up -d`). False for the
    /// other stacks (they always build).
    pub fn standalone_needs_build(&self) -> bool {
        if self.stack != Stack::Standalone {
            return true;
        }
        let Some(path) = self.compose_file_path() else {
            return true;
        };
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|c| crate::compose::parse(&c).ok())
            .map(|doc| crate::compose::has_build(&doc))
            .unwrap_or(true)
    }

    pub fn docker_env(&self) -> String {
        format!("{}/.env", self.docker_dir)
    }
}

/// Project name must be valid as all three of: a DNS label, an S3 bucket
/// name, and (with `-` -> `_`) a database name (must start with a letter).
pub fn validate_project(name: &str) -> Validation {
    let ok = (3..=63).contains(&name.len())
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && name
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Validation::Valid
    } else {
        Validation::Invalid(ErrorMessage::Custom(
            "3-63 chars, lowercase letters/digits/hyphens, must start with a letter".into(),
        ))
    }
}

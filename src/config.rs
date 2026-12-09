use inquire::validator::{ErrorMessage, Validation};

/// Database backend for the project stack: selects the compose template and
/// the database helper script.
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
    /// Absolute path of the Laravel project root the tool was run from.
    pub project_dir: String,
    pub db: DbFlavor,
    pub app_port: u16,
    pub vite_port: u16,
    /// Homelab docker repo root (templates, scripts, shared .env).
    pub docker_dir: String,
}

impl Answers {
    /// Fully-qualified site name: `<project>.amolw.fyi` (wildcard DNS + cert).
    pub fn fqn(&self) -> String {
        format!("{}.amolw.fyi", self.project)
    }

    pub fn app_url(&self) -> String {
        format!("https://{}", self.fqn())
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

    pub fn templates_dir(&self) -> String {
        format!("{}/docker/laravel", self.docker_dir)
    }

    pub fn script_path(&self) -> String {
        format!("{}/services/{}", self.docker_dir, self.db.create_script())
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
        && name.chars().last().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Validation::Valid
    } else {
        Validation::Invalid(ErrorMessage::Custom(
            "3-63 chars, lowercase letters/digits/hyphens, must start with a letter".into(),
        ))
    }
}

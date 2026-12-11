use homelab_dev::config::{self, Answers, DbFlavor, Stack, validate_project};
use homelab_dev::execute;
use homelab_dev::generate::{self, Action};
use homelab_dev::rustfs;
use std::collections::BTreeSet;

fn laravel_answers() -> Answers {
    Answers {
        project: "ztest".into(),
        project_dir: "/home/amolw/personal/ztest".into(),
        stack: Stack::Laravel,
        db: Some(DbFlavor::MariaDb),
        app_port: 9111,
        dev_port: 9112,
        docker_dir: "/home/amolw/docker".into(),
        taken_ports: None,
    }
}

fn nextjs_answers() -> Answers {
    Answers {
        stack: Stack::Nextjs,
        db: None,
        ..laravel_answers()
    }
}

/// A standalone project dir with a Blinko-shaped compose file; returns
/// the dir path (caller must clean up).
fn standalone_dir(tag: &str, compose: &str) -> String {
    let dir = std::env::temp_dir().join(format!("homelab-dev-standalone-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("docker-compose.yml"), compose).unwrap();
    std::fs::write(dir.join(".env"), "").unwrap();
    dir.display().to_string()
}

fn standalone_answers(tag: &str, compose: &str, taken: Option<BTreeSet<u16>>) -> (Answers, String) {
    let dir = standalone_dir(tag, compose);
    let a = Answers {
        project: "blinko".into(),
        project_dir: dir.clone(),
        stack: Stack::Standalone,
        db: None,
        app_port: 1111,
        dev_port: 0,
        docker_dir: "/home/amolw/docker".into(),
        taken_ports: taken,
    };
    (a, dir)
}

const BLINKO_COMPOSE: &str = r#"services:
  blinko:
    image: blinkospace/blinko:latest
    container_name: blinko
    ports:
      - '1111:1111'
    environment:
      - JWT_SECRET=changeme
    volumes:
      - ./data:/app/data
    restart: unless-stopped
"#;

fn keys() -> (rustfs::RootKeys, rustfs::Keys) {
    (
        rustfs::RootKeys {
            access: "rootaccess".into(),
            secret: "rootsecret".into(),
        },
        rustfs::Keys {
            access: "projaccess".into(),
            secret: "projsecret".into(),
        },
    )
}

fn plan() -> Vec<Action> {
    let (root, aws) = keys();
    generate::build_plan(&laravel_answers(), Some((&root, &aws)))
}

fn next_plan() -> Vec<Action> {
    generate::build_plan(&nextjs_answers(), None)
}

fn vhost_conf(steps: &[Action]) -> String {
    steps
        .iter()
        .find_map(|a| match a {
            Action::Run(s) if s.program == "tee" && s.args[0].starts_with("/etc/nginx/") => {
                Some(s.stdin.clone().expect("vhost stdin"))
            }
            _ => None,
        })
        .expect("vhost step")
}

#[test]
fn fqn_and_derived_names() {
    let a = laravel_answers();
    assert_eq!(a.fqn(), "ztest.amolw.fyi");
    assert_eq!(a.app_url(), "https://ztest.amolw.fyi");
    assert_eq!(a.dev_fqn(), "ztest-dev.amolw.fyi");
    assert_eq!(a.dev_url(), "https://ztest-dev.amolw.fyi");
    assert_eq!(a.dbname(), "ztest");
    assert_eq!(a.db_user(), "ztest_user");
    assert_eq!(a.bucket(), "ztest");
    assert_eq!(a.bucket_policy(), "ztest-rw");
    assert_eq!(a.redis_prefix(), "ztest_");
    assert_eq!(a.dev_port_key(), "VITE_PORT");
    assert_eq!(
        a.vhost_path(),
        "/etc/nginx/sites-available/ztest.amolw.fyi.conf"
    );
    assert_eq!(
        a.templates_dir().as_deref(),
        Some("/home/amolw/docker/docker/laravel")
    );

    let next = nextjs_answers();
    assert_eq!(next.dev_fqn(), "ztest-dev.amolw.fyi");
    assert_eq!(next.dev_port_key(), "APP_DEV_PORT");
    assert_eq!(
        next.vhost_dev_path().as_deref(),
        Some("/etc/nginx/sites-available/ztest-dev.amolw.fyi.conf")
    );
    assert_eq!(
        next.templates_dir().as_deref(),
        Some("/home/amolw/docker/docker/nextjs")
    );

    let mut hyphenated = laravel_answers();
    hyphenated.project = "my-app".into();
    assert_eq!(hyphenated.fqn(), "my-app.amolw.fyi");
    assert_eq!(hyphenated.dev_fqn(), "my-app-dev.amolw.fyi");
    assert_eq!(hyphenated.dbname(), "my_app");
    assert_eq!(hyphenated.db_user(), "my_app_user");
    assert_eq!(hyphenated.redis_prefix(), "my-app_");
}

#[test]
fn detect_stack_from_project_layout() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("homelab-dev-detect-{}", std::process::id()));
    let touch = |rel: &str| {
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(rel), "").unwrap();
    };

    assert_eq!(config::detect_stack(&dir.display().to_string()), None);

    touch("artisan");
    assert_eq!(
        config::detect_stack(&dir.display().to_string()),
        Some(Stack::Laravel)
    );
    fs::remove_file(dir.join("artisan")).unwrap();

    touch("next.config.ts");
    assert_eq!(
        config::detect_stack(&dir.display().to_string()),
        Some(Stack::Nextjs)
    );
    fs::remove_file(dir.join("next.config.ts")).unwrap();

    touch("package.json");
    assert_eq!(config::detect_stack(&dir.display().to_string()), None);
    fs::write(
        dir.join("package.json"),
        r#"{"dependencies": {"next": "16.5.1"}}"#,
    )
    .unwrap();
    assert_eq!(
        config::detect_stack(&dir.display().to_string()),
        Some(Stack::Nextjs)
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn validate_project_rules() {
    for ok in ["ztest", "my-app", "abc123", "a".repeat(63).as_str()] {
        assert_eq!(
            validate_project(ok),
            inquire::validator::Validation::Valid,
            "{ok}"
        );
    }
    for bad in [
        "", "ab", // too short
        "-abc", "9abc", // bad start
        "abc-", // bad end
        "MyApp", "my_app", "my.app", // bad chars
        "a b",    // space
    ] {
        assert_ne!(
            validate_project(bad),
            inquire::validator::Validation::Valid,
            "{bad}"
        );
    }
    assert_ne!(
        validate_project(&"a".repeat(64)),
        inquire::validator::Validation::Valid
    );
}

#[test]
fn vhost_proxies_app_and_vite_ports() {
    let conf = vhost_conf(&plan());
    assert!(conf.contains("server_name ztest.amolw.fyi;"));
    assert!(conf.contains("listen 100.100.249.0:80;"));
    assert!(conf.contains("listen 100.100.249.0:443 ssl http2;"));
    assert!(conf.contains("include snippets/edge-ssl.conf;"));
    assert!(conf.contains("return 301 https://$host$request_uri;"));
    assert!(conf.contains("proxy_pass http://127.0.0.1:9111;"));
    assert!(conf.contains("proxy_pass http://127.0.0.1:9112;"));
    assert!(conf.contains("proxy_set_header Upgrade $http_upgrade;"));
    assert!(
        conf.contains(
            "location ~ ^/(?:@vite|@id|@fs|@laravel-vite|__laravel_vite_plugin__|__vite_hmr|node_modules|resources)(?:/|$) {"
        )
    );
    assert!(conf.contains("access_log /var/log/nginx/ztest.amolw.fyi.access.log;"));
    assert!(conf.contains("error_log  /var/log/nginx/ztest.amolw.fyi.error.log;"));
}

#[test]
fn vhost_ports_follow_answers() {
    let mut a = laravel_answers();
    a.app_port = 9310;
    a.dev_port = 9311;
    let (root, aws) = keys();
    let conf = vhost_conf(&generate::build_plan(&a, Some((&root, &aws))));
    assert!(conf.contains("proxy_pass http://127.0.0.1:9310;"));
    assert!(conf.contains("proxy_pass http://127.0.0.1:9311;"));
}

#[test]
fn copy_steps_use_flavor_templates() {
    let steps = plan();
    let cp: Vec<&generate::Step> = steps
        .iter()
        .filter_map(|a| match a {
            Action::Run(s) if s.program == "cp" => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(cp.len(), 2);
    assert_eq!(
        cp[0].args,
        vec![
            "/home/amolw/docker/docker/laravel/docker-compose.mariadb.yml",
            "/home/amolw/personal/ztest/docker-compose.yml"
        ]
    );
    assert!(cp[0].description.contains("MariaDB"));
    assert_eq!(
        cp[1].args,
        vec![
            "-r",
            "/home/amolw/docker/docker/laravel/nginx",
            "/home/amolw/docker/docker/laravel/php",
            "/home/amolw/personal/ztest"
        ]
    );

    // Postgres flavor swaps compose file + script.
    let mut a = laravel_answers();
    a.db = Some(DbFlavor::Postgres);
    let (root, aws) = keys();
    let pg_steps = generate::build_plan(&a, Some((&root, &aws)));
    let cp_pg: Vec<&generate::Step> = pg_steps
        .iter()
        .filter_map(|s| match s {
            Action::Run(s) if s.program == "cp" => Some(s),
            _ => None,
        })
        .collect();
    assert!(cp_pg[0].args[0].ends_with("docker-compose.postgres.yml"));
    assert!(cp_pg[0].description.contains("PostgreSQL"));
}

#[test]
fn db_step_runs_script_with_dbname() {
    let steps = plan();
    let db = steps
        .iter()
        .find_map(|a| match a {
            Action::Db(s) => Some(s.clone()),
            _ => None,
        })
        .expect("db step");
    assert_eq!(db.program, "bash");
    assert_eq!(
        db.args,
        vec!["/home/amolw/docker/services/create-mariadb-db.sh", "ztest"]
    );
}

#[test]
fn mc_steps_are_scoped_to_project_bucket() {
    let steps = plan();
    let mc: Vec<&generate::Step> = steps
        .iter()
        .filter_map(|a| match a {
            Action::Run(s) if s.program == "mc" => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(mc.len(), 5);

    // Isolated MC_CONFIG_DIR, never the user's ~/.mc.
    for s in &mc {
        assert!(
            s.env
                .iter()
                .any(|(k, v)| k == "MC_CONFIG_DIR" && v.contains("homelab-dev-mc-"))
        );
    }

    assert_eq!(mc[0].args[0], "alias");
    assert_eq!(mc[0].args[1], "set");
    assert_eq!(&mc[0].args[2], "homelab-dev");
    assert_eq!(&mc[0].args[3], "http://127.0.0.1:9000");
    assert_eq!(&mc[0].args[4], "rootaccess");
    assert_eq!(&mc[0].args[5], "rootsecret");

    assert_eq!(&mc[1].args[0], "mb");
    assert_eq!(&mc[1].args[1], "--ignore-existing");
    assert_eq!(&mc[1].args[2], "homelab-dev/ztest");

    assert_eq!(
        &mc[2].args[..4],
        &["admin", "policy", "create", "homelab-dev"]
    );
    assert_eq!(&mc[2].args[4], "ztest-rw");
    assert!(mc[2].args[5].ends_with("homelab-dev-policy-ztest.json"));

    assert_eq!(&mc[3].args[..4], &["admin", "user", "add", "homelab-dev"]);
    assert_eq!(&mc[3].args[4], "projaccess");
    assert_eq!(&mc[3].args[5], "projsecret");

    assert_eq!(
        &mc[4].args[..5],
        &["admin", "policy", "attach", "homelab-dev", "ztest-rw"]
    );
    assert_eq!(&mc[4].args[6], "projaccess");
}

#[test]
fn secrets_are_masked_in_describe() {
    let steps = plan();
    let alias = steps
        .iter()
        .find_map(|a| match a {
            Action::Run(s) if s.program == "mc" && s.args[0] == "alias" => Some(s.clone()),
            _ => None,
        })
        .expect("alias step");
    let mask = vec!["rootsecret".to_string(), "projsecret".to_string()];
    let rendered = execute::describe_step_masked(&alias, &mask);
    assert!(!rendered.contains("rootsecret"));
    assert!(!rendered.contains("projsecret"));
    assert!(rendered.contains("***"));
    assert!(rendered.contains("rootaccess"));
}

#[test]
fn write_env_precedes_vhost_which_precedes_compose_up() {
    let steps = plan();
    let position =
        |pred: &dyn Fn(&Action) -> bool| steps.iter().position(pred).expect("action found");
    let write_env = position(&|a| matches!(a, Action::WriteEnv));
    let vhost = position(&|a| matches!(a, Action::Run(s) if s.program == "tee"));
    let up = position(&|a| matches!(a, Action::Run(s) if s.args.contains(&"up".to_string())));
    let verify = position(&|a| matches!(a, Action::Run(s) if s.program == "curl"));
    assert!(write_env < vhost);
    assert!(vhost < up);
    assert!(up < verify);
}

#[test]
fn compose_up_runs_in_project_dir_without_sudo() {
    let steps = plan();
    let up = steps
        .iter()
        .find_map(|a| match a {
            Action::Run(s) if s.args.contains(&"up".to_string()) => Some(s.clone()),
            _ => None,
        })
        .expect("compose up step");
    assert_eq!(up.program, "docker");
    assert_eq!(&up.args[..2], &["compose", "up"]);
    assert!(up.args.contains(&"-d".to_string()));
    assert!(up.args.contains(&"--build".to_string()));
    assert!(!up.sudo);
    assert_eq!(up.cwd.as_deref(), Some("/home/amolw/personal/ztest"));
}

#[test]
fn privileged_steps_are_marked_sudo() {
    let steps = plan();
    let sudo_programs: Vec<&str> = steps
        .iter()
        .filter_map(|a| match a {
            Action::Run(s) if s.sudo => Some(s.program.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(sudo_programs, vec!["tee", "ln", "nginx", "systemctl"]);
}

#[test]
fn infra_check_probes_flavor_container_and_network() {
    let steps = plan();
    let check = steps
        .iter()
        .find_map(|a| match a {
            Action::Run(s) if s.program == "sh" => Some(s.clone()),
            _ => None,
        })
        .expect("infra check step");
    let script = &check.args[1];
    assert!(script.contains("docker network inspect dev"));
    assert!(script.contains("for c in mariadb redis mailpit rustfs; do"));

    let mut a = laravel_answers();
    a.db = Some(DbFlavor::Postgres);
    let (root, aws) = keys();
    let pg = generate::build_plan(&a, Some((&root, &aws)));
    let check = pg
        .iter()
        .find_map(|s| match s {
            Action::Run(s) if s.program == "sh" => Some(s.clone()),
            _ => None,
        })
        .expect("infra check step");
    assert!(check.args[1].contains("for c in postgres redis mailpit rustfs; do"));
}

#[test]
fn env_updates_fill_every_key() {
    let (root, aws) = keys();
    let _ = root;
    let a = laravel_answers();
    let updates = generate::env_updates(&a, "dbpw", &aws, "redispw");
    let value = |k: &str| {
        updates
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    assert_eq!(value("APP_PORT"), "9111");
    assert_eq!(value("VITE_PORT"), "9112");
    assert_eq!(value("APP_URL"), "https://ztest.amolw.fyi");
    // UID/GID pinned to the invoking user (numeric, non-empty).
    assert!(
        value("UID").parse::<u32>().is_ok(),
        "UID={:?}",
        value("UID")
    );
    assert!(
        value("GID").parse::<u32>().is_ok(),
        "GID={:?}",
        value("GID")
    );
    assert_eq!(
        value("VITE_DEV_SERVER_URL"),
        "http://localhost:${VITE_PORT}"
    );
    assert_eq!(value("DB_CONNECTION"), "mysql");
    assert_eq!(value("DB_HOST"), "mariadb");
    assert_eq!(value("DB_PORT"), "3306");
    assert_eq!(value("DB_DATABASE"), "ztest");
    assert_eq!(value("DB_USERNAME"), "ztest_user");
    assert_eq!(value("DB_PASSWORD"), "dbpw");
    assert_eq!(value("CACHE_STORE"), "redis");
    assert_eq!(value("CACHE_DRIVER"), "redis");
    assert_eq!(value("SESSION_DRIVER"), "redis");
    assert_eq!(value("QUEUE_CONNECTION"), "redis");
    assert_eq!(value("REDIS_HOST"), "redis");
    assert_eq!(value("REDIS_PASSWORD"), "redispw");
    assert_eq!(value("REDIS_PREFIX"), "ztest_");
    assert_eq!(value("MAIL_HOST"), "mailpit");
    assert_eq!(value("MAIL_FROM_NAME"), "${APP_NAME}");
    assert_eq!(value("FILESYSTEM_DISK"), "s3");
    assert_eq!(value("AWS_ACCESS_KEY_ID"), "projaccess");
    assert_eq!(value("AWS_SECRET_ACCESS_KEY"), "projsecret");
    assert_eq!(value("AWS_BUCKET"), "ztest");
    assert_eq!(value("AWS_ENDPOINT"), "http://rustfs:9000");
    assert_eq!(value("AWS_USE_PATH_STYLE_ENDPOINT"), "true");
}

#[test]
fn env_updates_follow_pg_flavor() {
    let mut a = laravel_answers();
    a.db = Some(DbFlavor::Postgres);
    let (_, aws) = keys();
    let updates = generate::env_updates(&a, "dbpw", &aws, "rpw");
    let value = |k: &str| {
        updates
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    assert_eq!(value("DB_CONNECTION"), "pgsql");
    assert_eq!(value("DB_HOST"), "postgres");
    assert_eq!(value("DB_PORT"), "5432");
}

#[test]
fn bucket_policy_grants_only_that_bucket() {
    let policy = rustfs::bucket_policy("ztest");
    assert!(policy.contains("\"arn:aws:s3:::ztest\""));
    assert!(policy.contains("\"arn:aws:s3:::ztest/*\""));
    assert!(policy.contains("\"Action\":[\"s3:*\"]"));
    assert!(!policy.contains("ztest2"));
}

#[test]
fn generated_keys_are_64_hex() {
    for _ in 0..20 {
        let k = rustfs::generate_keys();
        for key in [&k.access, &k.secret] {
            assert_eq!(key.len(), 64);
            assert!(key.chars().all(|c| c.is_ascii_hexdigit()));
        }
    }
}

#[test]
fn mc_release_url_matches_arch() {
    let url = rustfs::mc_release_url("x86_64").unwrap();
    assert!(url.contains("mc.linux-amd64."));
    assert!(url.ends_with(rustfs::MC_RELEASE));
    assert!(
        rustfs::mc_release_url("aarch64")
            .unwrap()
            .contains("linux-arm64")
    );
    assert!(rustfs::mc_release_url("sparc").is_none());
}

#[test]
fn parse_rustfs_root_from_docker_env() {
    let env = "MARIADB_ROOT_PASSWORD='x'\nRUSTFS_ACCESS_KEY=abc\nRUSTFS_SECRET_KEY='def'\n";
    let root = rustfs::parse_rustfs_root(env).unwrap();
    assert_eq!(root.access, "abc");
    assert_eq!(root.secret, "def");
    assert!(rustfs::parse_rustfs_root("RUSTFS_ACCESS_KEY=abc\n").is_none());
    assert!(rustfs::parse_rustfs_root("").is_none());
}

// ----- Next.js stacks (minimal: no db, no RustFS) -----

#[test]
fn nextjs_plan_has_no_db_or_rustfs_steps() {
    let steps = next_plan();
    assert!(
        steps.iter().all(|a| !matches!(a, Action::Db(_))),
        "no database step"
    );
    assert!(
        steps
            .iter()
            .all(|a| !matches!(a, Action::EnsureMc | Action::PolicyFile { .. })),
        "no mc bootstrap or policy step"
    );
    assert!(
        steps
            .iter()
            .all(|a| !matches!(a, Action::Run(s) if s.program == "mc")),
        "no mc steps"
    );
    assert!(
        steps.iter().all(
            |a| !matches!(a, Action::Run(s) if s.args.iter().any(|arg| arg.contains("artisan")))
        ),
        "no artisan config:clear step"
    );
}

#[test]
fn nextjs_plan_copies_compose_and_dockerfile() {
    let steps = next_plan();
    let cp: Vec<&generate::Step> = steps
        .iter()
        .filter_map(|a| match a {
            Action::Run(s) if s.program == "cp" => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(cp.len(), 1);
    assert_eq!(
        cp[0].args,
        vec![
            "/home/amolw/docker/docker/nextjs/docker-compose.yml",
            "/home/amolw/docker/docker/nextjs/Dockerfile",
            "/home/amolw/personal/ztest",
        ]
    );
}

#[test]
fn nextjs_infra_check_is_docker_only() {
    let steps = next_plan();
    // No dev-network/containers script (that is Laravel's shared infra).
    assert!(
        steps
            .iter()
            .all(|a| !matches!(a, Action::Run(s) if s.program == "sh"))
    );
    assert!(steps.iter().any(|a| matches!(a,
        Action::Run(s) if s.program == "docker" && s.args == ["ps", "--format", "{{.Names}}"]
    )));
}

#[test]
fn nextjs_plan_writes_prod_and_dev_vhosts() {
    let steps = next_plan();
    let vhosts: Vec<&generate::Step> = steps
        .iter()
        .filter_map(|a| match a {
            Action::Run(s) if s.program == "tee" => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(vhosts.len(), 2);

    let prod = vhosts[0].stdin.clone().expect("prod vhost stdin");
    assert_eq!(
        vhosts[0].args[0],
        "/etc/nginx/sites-available/ztest.amolw.fyi.conf"
    );
    assert!(prod.contains("server_name ztest.amolw.fyi;"));
    assert!(prod.contains("proxy_pass http://127.0.0.1:9111;"));
    assert!(prod.contains("proxy_buffering off;"));
    assert!(prod.contains("proxy_read_timeout 300s;"));
    // Dev vhost is the only one carrying the HMR websocket headers.
    assert!(!prod.contains("Upgrade $http_upgrade;"));

    let dev = vhosts[1].stdin.clone().expect("dev vhost stdin");
    assert_eq!(
        vhosts[1].args[0],
        "/etc/nginx/sites-available/ztest-dev.amolw.fyi.conf"
    );
    assert!(dev.contains("server_name ztest-dev.amolw.fyi;"));
    assert!(dev.contains("proxy_pass http://127.0.0.1:9112;"));
    assert!(dev.contains("proxy_set_header Upgrade $http_upgrade;"));
    assert!(dev.contains("proxy_set_header Connection $connection_upgrade;"));
}

#[test]
fn nextjs_privileged_step_order() {
    let steps = next_plan();
    let sudo_programs: Vec<&str> = steps
        .iter()
        .filter_map(|a| match a {
            Action::Run(s) if s.sudo => Some(s.program.as_str()),
            _ => None,
        })
        .collect();
    // Two vhosts written, both enabled, then test + reload.
    assert_eq!(
        sudo_programs,
        vec!["tee", "tee", "ln", "ln", "nginx", "systemctl"]
    );
}

#[test]
fn nextjs_env_updates_are_minimal() {
    let (_, aws) = keys();
    let a = nextjs_answers();
    let updates = generate::env_updates(&a, "dbpw", &aws, "redispw");
    let keys: Vec<&str> = updates.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "UID",
            "GID",
            "APP_PORT",
            "APP_URL",
            "APP_DEV_PORT",
            "NEXT_TELEMETRY_DISABLED"
        ]
    );
    let value = |k: &str| {
        updates
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    assert_eq!(value("APP_PORT"), "9111");
    assert_eq!(value("APP_DEV_PORT"), "9112");
    assert_eq!(value("APP_URL"), "https://ztest.amolw.fyi");
    assert_eq!(value("NEXT_TELEMETRY_DISABLED"), "1");
}

// ----- Standalone stacks (the app's own compose file) -----

#[test]
fn detect_standalone_from_compose_file() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("homelab-dev-detect-sa-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let d = dir.display().to_string();
    assert_eq!(config::detect_stack(&d), None);
    fs::write(dir.join("docker-compose.yml"), "services: {}\n").unwrap();
    assert_eq!(config::detect_stack(&d), Some(Stack::Standalone));
    // artisan still wins over the compose file.
    fs::write(dir.join("artisan"), "").unwrap();
    assert_eq!(config::detect_stack(&d), Some(Stack::Laravel));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn standalone_plan_rewrites_compose_and_skips_extra_steps() {
    let (a, dir) = standalone_answers("plan", BLINKO_COMPOSE, Some(BTreeSet::new()));
    let plan = generate::build_plan(&a, None);

    // The rewrite action carries loopback-pinned ports.
    let rewrite = plan
        .iter()
        .find_map(|p| match p {
            Action::RewriteCompose { content, .. } => Some(content.clone()),
            _ => None,
        })
        .expect("rewrite action");
    assert!(rewrite.contains("- \"127.0.0.1:1111:1111\""));
    assert!(rewrite.contains("image: blinkospace/blinko:latest"));

    // No db/rustfs/mc/tweaks steps, no template copies.
    assert!(plan.iter().all(|p| !matches!(p, Action::Db(_))));
    assert!(
        plan.iter()
            .all(|p| !matches!(p, Action::EnsureMc | Action::PolicyFile { .. } | Action::PatchTweaks))
    );
    assert!(plan.iter().all(|p| !matches!(p, Action::Run(s) if s.program == "cp" || s.program == "mc")));

    // Image-only stack: compose up without --build.
    let up = plan
        .iter()
        .find_map(|p| match p {
            Action::Run(s) if s.args.contains(&"up".to_string()) => Some(s.clone()),
            _ => None,
        })
        .expect("compose up step");
    assert!(!up.args.contains(&"--build".to_string()));

    // One vhost (no dev vhost), proxying the compose port.
    let vhosts: Vec<&generate::Step> = plan
        .iter()
        .find_map(|p| match p {
            Action::Run(s) if s.program == "tee" => Some(vec![s]),
            _ => None,
        })
        .unwrap_or_default();
    assert_eq!(vhosts.len(), 1);
    let conf = vhosts[0].stdin.clone().unwrap();
    assert!(conf.contains("server_name blinko.amolw.fyi;"));
    assert!(conf.contains("proxy_pass http://127.0.0.1:1111;"));
    assert!(conf.contains("proxy_buffering off;"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn standalone_env_updates_are_minimal() {
    let (_, aws) = keys();
    let (a, dir) = standalone_answers("env", BLINKO_COMPOSE, None);
    let updates = generate::env_updates(&a, "dbpw", &aws, "redispw");
    let keys: Vec<&str> = updates.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, vec!["UID", "GID", "APP_PORT", "APP_URL"]);
    let value = |k: &str| {
        updates
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    assert_eq!(value("APP_URL"), "https://blinko.amolw.fyi");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn standalone_with_build_section_uses_build_flag() {
    let compose = "services:\n  web:\n    build: .\n    ports:\n      - '8080:8080'\n";
    let (a, dir) = standalone_answers("build", compose, Some(BTreeSet::new()));
    let plan = generate::build_plan(&a, None);
    let up = plan
        .iter()
        .find_map(|p| match p {
            Action::Run(s) if s.args.contains(&"up".to_string()) => Some(s.clone()),
            _ => None,
        })
        .expect("compose up step");
    assert!(up.args.contains(&"--build".to_string()));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn standalone_remaps_conflicting_port() {
    let (a, dir) = standalone_answers("conflict", BLINKO_COMPOSE, Some(BTreeSet::from([1111])));
    let plan = generate::build_plan(&a, None);
    let rewrite = plan
        .iter()
        .find_map(|p| match p {
            Action::RewriteCompose { content, .. } => Some(content.clone()),
            _ => None,
        })
        .expect("rewrite action");
    assert!(rewrite.contains("- \"127.0.0.1:9100:1111\""));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn standalone_missing_compose_file_fails_gracefully() {
    let mut a = standalone_answers("missing", BLINKO_COMPOSE, None).0;
    a.project_dir = "/nonexistent-homelab-dev-test".into();
    // Plan building does not panic; the rewrite becomes a failing step.
    let plan = generate::build_plan(&a, None);
    assert!(
        plan.iter()
            .any(|p| matches!(p, Action::Run(s) if s.program == "false"))
    );
}

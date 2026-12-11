use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, bail};
use homelab_dev::config::{self, Answers, DbFlavor, Stack};
use homelab_dev::env_file;
use homelab_dev::execute::{self, Failure};
use homelab_dev::generate::{self, Action};
use homelab_dev::ports;
use homelab_dev::rustfs;
use homelab_dev::tweaks;
use homelab_dev::ui;
use inquire::{Confirm, Select, Text};
use owo_colors::OwoColorize;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let execute_now = args.iter().any(|a| a == "-y" || a == "--yes");
    let pgsql = args.iter().any(|a| a == "--pgsql");
    let next_flag = args.iter().any(|a| a == "--next");
    let laravel_flag = args.iter().any(|a| a == "--laravel");
    let standalone_flag = args.iter().any(|a| a == "--standalone");
    let flags = ["-y", "--yes", "--pgsql", "--next", "--laravel", "--standalone"];
    let forced = [
        next_flag.then_some(Stack::Nextjs),
        laravel_flag.then_some(Stack::Laravel),
        standalone_flag.then_some(Stack::Standalone),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if forced.len() > 1 {
        bail!("--next, --laravel and --standalone are mutually exclusive");
    }
    let positional: Vec<String> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .cloned()
        .collect();
    for a in &args {
        if a.starts_with('-') && !flags.contains(&a.as_str()) {
            bail!(
                "unknown flag {a}\nusage: homelab-dev [project] [-y] [--pgsql] [--next|--laravel|--standalone]"
            );
        }
    }

    // The tool always operates on the project it is run from. The stack is
    // detected from the project layout; --next/--laravel override it.
    let project_dir = std::env::current_dir()
        .context("cannot resolve current directory")?
        .canonicalize()
        .unwrap_or_else(|_| std::env::current_dir().expect("cwd"));
    let project_dir = project_dir.display().to_string();
    let stack = match forced.first() {
        Some(s) => *s,
        None => config::detect_stack(&project_dir).with_context(|| {
            format!(
                "cannot detect the stack of {} (no artisan, no next config, no compose file) — \
                 pass --next, --laravel or --standalone",
                project_dir
            )
        })?,
    };
    let interactive = positional.is_empty();

    println!("{}", ui::banner());
    println!(
        "  {}\n",
        format!(
            "{} stack provisioning, interactive",
            stack.label().to_lowercase()
        )
        .dimmed()
    );

    let docker_dir = expand_tilde("~/docker");
    let personal_dir = expand_tilde("~/personal");

    let (project, db) = match positional.first() {
        None => prompt_identity(stack, &project_dir)?,
        Some(name) => (
            name.trim().to_lowercase(),
            match stack {
                Stack::Laravel => Some(if pgsql {
                    DbFlavor::Postgres
                } else {
                    DbFlavor::MariaDb
                }),
                Stack::Nextjs | Stack::Standalone => {
                    if pgsql {
                        println!(
                            "{}",
                            ui::warn(
                                "--pgsql has no effect on this stack (no database provisioning)"
                            )
                        );
                    }
                    None
                }
            },
        ),
    };
    if config::validate_project(&project) != inquire::validator::Validation::Valid {
        bail!(
            "invalid project name '{project}': 3-63 chars, lowercase letters/digits/hyphens, starts with a letter"
        );
    }

    // Shared infra files must be where we expect them. Standalone stacks
    // need nothing from the docker repo (the compose file is the app's own).
    let mut required = Vec::new();
    match stack {
        Stack::Laravel => {
            let templates = format!("{docker_dir}/docker/laravel");
            let db = db.expect("interactive Laravel prompts always set db");
            required.push(format!("{docker_dir}/.env"));
            required.push(format!("{}/{}", templates, db.compose_file()));
            required.push(format!("{templates}/nginx"));
            required.push(format!("{templates}/php"));
            required.push(format!("{}/services/{}", docker_dir, db.create_script()));
        }
        Stack::Nextjs => {
            let templates = format!("{docker_dir}/docker/nextjs");
            required.push(format!("{templates}/docker-compose.yml"));
            required.push(format!("{templates}/Dockerfile"));
        }
        Stack::Standalone => {
            let compose = config::compose_file_name(&project_dir).with_context(|| {
                format!("no docker-compose.yml found in {project_dir} — standalone stacks need the app's own compose file")
            })?;
            required.push(format!("{project_dir}/{compose}"));
        }
    }
    for path in &required {
        if !Path::new(path).exists() {
            bail!("missing {path} — expected the homelab docker repo at {docker_dir}");
        }
    }

    // Secrets only matter for Laravel (RustFS + redis); Next.js and
    // Standalone stacks never touch them.
    let (redis_password, root, aws) = if stack == Stack::Laravel {
        let docker_env = std::fs::read_to_string(format!("{docker_dir}/.env"))
            .with_context(|| format!("cannot read {docker_dir}/.env"))?;
        let redis_password = env_file::env_value(&docker_env, "REDIS_PASSWORD").unwrap_or_default();
        if redis_password.is_empty() {
            println!(
                "{}",
                ui::warn("REDIS_PASSWORD missing in ~/docker/.env — .env will get an empty value")
            );
        }
        let root = rustfs::parse_rustfs_root(&docker_env)
            .context("RUSTFS_ACCESS_KEY / RUSTFS_SECRET_KEY missing from ~/docker/.env")?;
        let aws = rustfs::generate_keys();
        (redis_password, Some(root), Some(aws))
    } else {
        (String::new(), None, None)
    };

    // Ports: the project's own .env ports stay reserved for itself (stable
    // re-runs — even outside 9100-9999, so manually provisioned projects
    // keep their ports); live listeners, docker publishes and sibling
    // projects' claims are taken.
    let own_env = std::fs::read_to_string(format!("{project_dir}/.env")).unwrap_or_default();
    let own_app = env_file::env_value(&own_env, "APP_PORT").and_then(|v| v.parse().ok());
    let dev_port_key = match stack {
        Stack::Laravel => "VITE_PORT",
        Stack::Nextjs | Stack::Standalone => "APP_DEV_PORT",
    };
    let own_dev = env_file::env_value(&own_env, dev_port_key).and_then(|v| v.parse().ok());
    let taken = ports::scan_taken(&personal_dir, &project_dir);

    let (app_port, dev_port) = match stack {
        // Standalone: no prompting. The compose file's own host ports are
        // resolved (remapped to the nearest free port when taken) and the
        // first one becomes APP_PORT; the others keep working under their
        // resolved ports (only reachable locally).
        Stack::Standalone => {
            let compose_path = config::compose_file_name(&project_dir)
                .map(|f| format!("{project_dir}/{f}"))
                .expect("existence checked above");
            let content = std::fs::read_to_string(&compose_path)
                .with_context(|| format!("cannot read {compose_path}"))?;
            let doc = homelab_dev::compose::parse(&content)?;
            let mappings = homelab_dev::compose::port_mappings(&doc);
            if mappings.is_empty() {
                bail!("no `ports:` entries in {compose_path} — nothing to proxy");
            }
            // Re-runs resolve the (already-rewritten) entries to the same
            // ports, so this stays stable. APP_PORT is the first resolved
            // mapping; a None (variable host port) is skipped.
            let (resolved, _changed) = homelab_dev::compose::resolve_ports(&mappings, &taken);
            let first = resolved
                .iter()
                .flatten()
                .copied()
                .next()
                .with_context(|| format!("no static host ports in {compose_path} — cannot pick APP_PORT"))?;
            (first, 0)
        }
        Stack::Laravel | Stack::Nextjs => {
            let app_port = if interactive {
                prompt_port(
                    "APP_PORT (web container, published on 127.0.0.1)",
                    &taken,
                    &[],
                    own_app,
                )?
            } else {
                own_app
                    .filter(|p| !taken.contains(p))
                    .unwrap_or_else(|| ports::nearest_free(&taken, &[], 1)[0])
            };
            let dev_port = if interactive {
                prompt_port(dev_port_prompt_label(stack), &taken, &[app_port], own_dev)?
            } else {
                own_dev
                    .filter(|p| !taken.contains(p) && *p != app_port)
                    .unwrap_or_else(|| ports::nearest_free(&taken, &[app_port], 1)[0])
            };
            (app_port, dev_port)
        }
    };

    let answers = Answers {
        project: project.clone(),
        project_dir: project_dir.clone(),
        stack,
        db,
        app_port,
        dev_port,
        docker_dir: docker_dir.clone(),
        taken_ports: Some(taken),
    };
    print_summary(&answers);

    let plan = generate::build_plan(&answers, root.as_ref().zip(aws.as_ref()));
    // Secrets never printed: shared root keys + the generated project keys.
    let mask: Vec<String> = match (&root, &aws) {
        (Some(root), Some(aws)) => vec![
            root.access.clone(),
            root.secret.clone(),
            aws.access.clone(),
            aws.secret.clone(),
        ],
        _ => Vec::new(),
    };

    if !execute_now {
        dry_run(&answers, &plan, &mask, &own_env, redis_password.is_empty());
        return Ok(());
    }

    // Execute.
    let mut failures: Vec<Failure> = Vec::new();
    let mut manual_notes: Vec<String> = Vec::new();
    let mut db_password = String::new();
    let total = plan.len();

    for (i, action) in plan.iter().enumerate() {
        match action {
            Action::Run(step) => {
                println!("{}", ui::step(i + 1, total, step.icon, &step.description));
                if let Err(f) = execute::run_step(step, &mask) {
                    println!("  {} {}", ui::ICON_CROSS.red(), "failed, continuing".red());
                    failures.push(f);
                }
            }
            Action::Db(step) => {
                println!("{}", ui::step(i + 1, total, step.icon, &step.description));
                match execute::run_step(step, &mask) {
                    Ok(out) => match parse_password(&out) {
                        Some(pw) => {
                            db_password = pw;
                            println!(
                                "  {} {}",
                                ui::ICON_CHECK.green(),
                                "credentials captured".dimmed()
                            );
                        }
                        None => {
                            println!(
                                "  {} {}",
                                ui::ICON_CROSS.red(),
                                "could not parse credentials".red()
                            );
                            failures.push(Failure {
                                description: "Parse database credentials from script output".into(),
                                command: execute::describe_step_masked(step, &mask),
                                output: out,
                            });
                        }
                    },
                    Err(f) => {
                        println!("  {} {}", ui::ICON_CROSS.red(), "failed, continuing".red());
                        failures.push(f);
                    }
                }
            }
            Action::EnsureMc => {
                println!(
                    "{}",
                    ui::step(
                        i + 1,
                        total,
                        ui::ICON_WRENCH,
                        "Ensure mc client is available"
                    )
                );
                if let Err(e) = ensure_mc(interactive) {
                    println!("  {} {}", ui::ICON_CROSS.red(), format!("{e:#}").red());
                    failures.push(Failure {
                        description: "Ensure mc client".into(),
                        command: "mc --version (or download to ~/.local/bin/mc)".into(),
                        output: format!("{e:#}"),
                    });
                }
            }
            Action::PolicyFile { path, content } => {
                println!(
                    "{}",
                    ui::step(
                        i + 1,
                        total,
                        ui::ICON_FILE,
                        &format!("Write bucket policy JSON to {path}")
                    )
                );
                if let Err(e) = std::fs::write(path, content) {
                    failures.push(Failure {
                        description: format!("Write policy file {path}"),
                        command: format!("write {path}"),
                        output: e.to_string(),
                    });
                }
            }
            Action::WriteEnv => {
                println!(
                    "{}",
                    ui::step(
                        i + 1,
                        total,
                        ui::ICON_CONFIG,
                        "Update .env (dedupe + fill values)"
                    )
                );
                write_env(
                    &answers,
                    &own_env,
                    aws.as_ref(),
                    &db_password,
                    &redis_password,
                    &mut failures,
                );
            }
            Action::RewriteCompose { path, content } => {
                println!(
                    "{}",
                    ui::step(
                        i + 1,
                        total,
                        ui::ICON_CONFIG,
                        &format!("Rewrite compose ports in {path} (loopback + free ports)")
                    )
                );
                let existing = std::fs::read_to_string(path).unwrap_or_default();
                if existing != *content {
                    if !existing.is_empty()
                        && let Err(e) = std::fs::write(format!("{path}.bak"), &existing)
                    {
                        failures.push(Failure {
                            description: format!("Backup {path} to {path}.bak"),
                            command: format!("cp {path} {path}.bak"),
                            output: e.to_string(),
                        });
                    }
                    if let Err(e) = std::fs::write(path, content) {
                        failures.push(Failure {
                            description: format!("Rewrite {path}"),
                            command: format!("write {path}"),
                            output: e.to_string(),
                        });
                    } else {
                        println!(
                            "  {} {} (backup at {path}.bak)",
                            ui::ICON_CHECK.green(),
                            "compose ports rewritten".green()
                        );
                    }
                } else {
                    println!(
                        "  {} {}",
                        ui::ICON_CHECK.green(),
                        "compose ports already resolved".dimmed()
                    );
                }
            }
            Action::PatchTweaks => {
                println!(
                    "{}",
                    ui::step(
                        i + 1,
                        total,
                        ui::ICON_CONFIG,
                        &tweaks::description(&answers)
                    )
                );
                for t in tweaks::apply(&answers) {
                    match &t.status {
                        tweaks::Status::Patched => {
                            println!(
                                "  {} {} patched (backup at <file>.bak)",
                                ui::ICON_CHECK.green(),
                                t.name
                            );
                        }
                        tweaks::Status::Unchanged => {
                            println!(
                                "  {} {} already correct",
                                ui::ICON_CHECK.green(),
                                t.name.dimmed()
                            );
                        }
                        tweaks::Status::Skipped(reason) => {
                            println!(
                                "  {} {} — {}",
                                ui::ICON_WARN.yellow(),
                                t.name.yellow(),
                                reason.dimmed()
                            );
                            manual_notes.push(format!("{}: {}", t.name, reason));
                        }
                    }
                }
            }
        }
    }

    if failures.is_empty() {
        println!(
            "\n{} Setup complete: {}",
            ui::ICON_CHECK,
            answers.app_url().yellow().bold()
        );
    } else {
        println!(
            "\n{} {} step(s) failed:",
            ui::ICON_CROSS,
            failures.len().to_string().red().bold()
        );
        for f in &failures {
            println!("\n  {} {}", ui::ICON_CROSS, f.description.red());
            println!("  {} {}", ui::ICON_WRENCH, f.command);
            if !f.output.is_empty() {
                println!("{}", f.output.dimmed());
            }
        }
        println!(
            "\n{} Fix the failures and re-run; completed steps are idempotent.",
            ui::info("")
        );
    }
    print_followups(&answers, &manual_notes);
    Ok(())
}

/// Interactive identity prompts: project name (defaults to the folder name)
/// and, for Laravel stacks, the database flavor.
fn prompt_identity(stack: Stack, project_dir: &str) -> Result<(String, Option<DbFlavor>)> {
    let default_name = basename(project_dir).to_lowercase();
    let project = Text::new(if stack == Stack::Laravel {
        "Project name (subdomain, bucket, database)"
    } else {
        "Project name (subdomain)"
    })
    .with_default(&default_name)
    .with_validator(|v: &str| Ok(config::validate_project(v.trim())))
    .prompt()?;
    let db = match stack {
        Stack::Laravel => {
            let db = Select::new(
                "Database",
                vec!["MariaDB".to_string(), "PostgreSQL".to_string()],
            )
            .with_starting_cursor(0)
            .prompt()?;
            Some(if db == "PostgreSQL" {
                DbFlavor::Postgres
            } else {
                DbFlavor::MariaDb
            })
        }
        Stack::Nextjs | Stack::Standalone => None,
    };
    Ok((project.trim().to_string(), db))
}

/// Prompt label for the dev-server port, named after the stack's key.
fn dev_port_prompt_label(stack: Stack) -> &'static str {
    match stack {
        Stack::Laravel => "VITE_PORT (node dev server, published on 127.0.0.1)",
        Stack::Nextjs => "APP_DEV_PORT (dev container, published on 127.0.0.1)",
        Stack::Standalone => "APP_DEV_PORT (dev container, published on 127.0.0.1)",
    }
}

/// Port prompt: the 5 free ports nearest 9100 (plus the project's own port
/// when it is free, even outside the range), cursor on the project's
/// current port when present (Enter = highlighted = default).
fn prompt_port(
    label: &str,
    taken: &BTreeSet<u16>,
    exclude: &[u16],
    own: Option<u16>,
) -> Result<u16> {
    let options = ports::prompt_options(taken, exclude, own);
    if options.is_empty() {
        bail!(
            "no free ports left in {}..={}",
            ports::PORT_MIN,
            ports::PORT_MAX
        );
    }
    let cursor = own
        .and_then(|p| options.iter().position(|o| *o == p))
        .unwrap_or(0);
    let choice = Select::new(
        label,
        options.iter().map(|p| p.to_string()).collect::<Vec<_>>(),
    )
    .with_starting_cursor(cursor)
    .prompt()?;
    choice
        .parse()
        .map_err(|e| anyhow::anyhow!("bad port selection: {e}"))
}

/// Dry run: print every planned step, a .env preview (with placeholders for
/// run-time secrets), manual follow-ups and the -y rerun command.
fn dry_run(a: &Answers, plan: &[Action], mask: &[String], own_env: &str, redis_missing: bool) {
    println!("{}", ui::section("The following will be executed"));
    for (i, action) in plan.iter().enumerate() {
        match action {
            Action::Run(step) | Action::Db(step) => {
                println!(
                    "{}",
                    ui::step(i + 1, plan.len(), step.icon, &step.description)
                );
                println!("  {}", execute::describe_step_masked(step, mask));
            }
            Action::EnsureMc => {
                println!(
                    "{}",
                    ui::step(
                        i + 1,
                        plan.len(),
                        ui::ICON_WRENCH,
                        "Ensure mc client (download to ~/.local/bin when missing)"
                    )
                );
            }
            Action::PolicyFile { path, .. } => {
                println!(
                    "{}",
                    ui::step(
                        i + 1,
                        plan.len(),
                        ui::ICON_FILE,
                        &format!("Write bucket policy JSON to {path}")
                    )
                );
            }
            Action::WriteEnv => {
                println!(
                    "{}",
                    ui::step(
                        i + 1,
                        plan.len(),
                        ui::ICON_CONFIG,
                        "Update .env (dedupe + fill values, backup to .env.bak)"
                    )
                );
            }
            Action::RewriteCompose { path, .. } => {
                println!(
                    "{}",
                    ui::step(
                        i + 1,
                        plan.len(),
                        ui::ICON_CONFIG,
                        &format!("Rewrite compose ports in {path} (loopback + free ports, backup to {path}.bak)")
                    )
                );
            }
            Action::PatchTweaks => {
                println!(
                    "{}",
                    ui::step(i + 1, plan.len(), ui::ICON_CONFIG, &tweaks::description(a))
                );
                println!(
                    "  {}",
                    "idempotent file patches, each backed up to <file>.bak".dimmed()
                );
            }
        }
    }

    println!(
        "\n{} {}",
        ui::ICON_FILE,
        ".env preview (values marked <…> are generated at run time)".bold()
    );
    let ph = "<generated at run>";
    let redis_ph = if redis_missing {
        ""
    } else {
        "<from ~/docker/.env>"
    };
    let placeholder_keys = rustfs::Keys {
        access: ph.to_string(),
        secret: ph.to_string(),
    };
    let updates = generate::env_updates(a, ph, &placeholder_keys, redis_ph);
    let (preview, _) = env_file::upsert(own_env, &updates);
    println!("{}", preview.dimmed());

    print_followups(a, &[]);

    let mut rerun = format!("homelab-dev {}", a.project);
    if a.stack == Stack::Laravel && a.db == Some(DbFlavor::Postgres) {
        rerun.push_str(" --pgsql");
    }
    rerun.push_str(" -y");
    println!(
        "\n{} {}",
        ui::info("Dry run — nothing executed. Apply it with:"),
        rerun.bright_blue().bold()
    );
}

/// Backup (pre-tool state) then rewrite .env with the computed values.
/// `aws` is `None` for Next.js stacks (the key set is stack-selected inside
/// `generate::env_updates` and never touches the S3 keys).
fn write_env(
    a: &Answers,
    existing: &str,
    aws: Option<&rustfs::Keys>,
    db_password: &str,
    redis_password: &str,
    failures: &mut Vec<Failure>,
) {
    if a.stack == Stack::Laravel && db_password.is_empty() {
        println!(
            "  {}",
            ui::warn("db password unknown (script failed?) — DB_PASSWORD written empty")
        );
    }
    let env_path = format!("{}/.env", a.project_dir);
    if !existing.is_empty()
        && let Err(e) = std::fs::write(format!("{env_path}.bak"), existing)
    {
        failures.push(Failure {
            description: "Backup .env to .env.bak".into(),
            command: format!("cp {env_path} {env_path}.bak"),
            output: e.to_string(),
        });
    }
    // Next.js stacks have no S3 keys; env_updates ignores them there.
    let empty_keys = rustfs::Keys {
        access: String::new(),
        secret: String::new(),
    };
    let updates = generate::env_updates(a, db_password, aws.unwrap_or(&empty_keys), redis_password);
    let (content, removed) = env_file::upsert(existing, &updates);
    if let Err(e) = std::fs::write(&env_path, content) {
        failures.push(Failure {
            description: "Write .env".into(),
            command: format!("write {env_path}"),
            output: e.to_string(),
        });
        return;
    }
    for line in &removed {
        println!(
            "  {} removed duplicate .env line (first occurrence wins): {}",
            ui::ICON_WARN.yellow(),
            line.dimmed()
        );
    }
    println!(
        "  {} {}",
        ui::ICON_CHECK.green(),
        "values written to .env".green()
    );
}

/// `Password:` line from the db helper script output.
fn parse_password(out: &str) -> Option<String> {
    out.lines()
        .map(str::trim_start)
        .find(|l| l.starts_with("Password:"))
        .map(|l| l["Password:".len()..].trim().to_string())
        .filter(|p| !p.is_empty())
}

/// mc must exist; offer to bootstrap it (auto-download in arg mode).
fn ensure_mc(interactive: bool) -> Result<()> {
    if rustfs::mc_available() {
        return Ok(());
    }
    let home = std::env::var("HOME").context("HOME is not set")?;
    let dest = format!("{home}/.local/bin/mc");
    if interactive {
        let yes = Confirm::new(&format!("mc not found — download it to {dest}?"))
            .with_default(true)
            .prompt()?;
        if !yes {
            bail!("declined — install mc yourself (see the homelab-dev README) and re-run");
        }
    } else {
        println!(
            "  {} mc not found, downloading to {dest}",
            ui::ICON_INFO.cyan()
        );
    }
    rustfs::install_mc(&dest)
}

fn print_summary(a: &Answers) {
    println!("{}", ui::section("Plan"));
    println!("{}", ui::label_value("Project", &a.project));
    println!("{}", ui::label_value("Directory", &a.project_dir));
    println!("{}", ui::label_value("Stack", a.stack.label()));
    println!("{}", ui::label_value("Site", &a.app_url()));
    if a.stack == Stack::Nextjs {
        println!("{}", ui::label_value("Dev site", &a.dev_url()));
    }
    if a.stack != Stack::Standalone {
        println!("{}", ui::label_value("APP_PORT", &a.app_port.to_string()));
        println!(
            "{}",
            ui::label_value(a.dev_port_key(), &a.dev_port.to_string())
        );
    } else {
        println!(
            "{}",
            ui::label_value(
                "APP_PORT",
                &format!("{} (from the compose file)", a.app_port)
            )
        );
    }
    if a.stack == Stack::Laravel {
        println!(
            "{}",
            ui::label_value("Database", &format!("{} / {}", a.dbname(), a.db_user()))
        );
        println!(
            "{}",
            ui::label_value(
                "Bucket",
                &format!("{} (policy {})", a.bucket(), a.bucket_policy())
            )
        );
    }
}

/// Anything the automated tweaks could not apply (unusual file shapes),
/// with the remediation for the cases the tool still leaves to the user.
fn print_followups(a: &Answers, notes: &[String]) {
    if !notes.is_empty() {
        println!(
            "\n{}",
            ui::section("Manual follow-ups (automation skipped these)")
        );
        for note in notes {
            println!("  {} {}", ui::ICON_WARN.yellow(), note);
        }
    }

    if a.stack == Stack::Laravel {
        // Only relevant after a prior root-run corrupted ownership; the
        // provisioning plan already runs the automated fixup.
        println!("\n{}", ui::section("If this stack ran as root before"));
        println!(
            "  {} vendor/ is not covered by the automatic fixup:",
            "1.".dimmed()
        );
        println!(
            "     {}",
            "docker compose run --rm --no-deps -u root --entrypoint sh node -c 'chown -R $(id -u):$(id -g) vendor'"
                .bright_blue()
        );
    }
}

/// Expand a leading `~` to the home dir.
fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path
        .strip_prefix("~/")
        .filter(|_| std::env::var_os("HOME").is_some())
    {
        return format!("{}/{rest}", std::env::var("HOME").unwrap());
    }
    path.to_string()
}

fn basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

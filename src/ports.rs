use std::collections::BTreeSet;
use std::process::Command;

/// Host port range reserved for per-project stacks (web + vite).
pub const PORT_MIN: u16 = 9100;
pub const PORT_MAX: u16 = 9999;
/// How many free ports the prompt offers.
pub const PORT_CHOICES: usize = 5;

pub fn in_range(p: u16) -> bool {
    (PORT_MIN..=PORT_MAX).contains(&p)
}

/// The `n` free ports closest to `PORT_MIN` (scanning upward).
pub fn nearest_free(taken: &BTreeSet<u16>, exclude: &[u16], n: usize) -> Vec<u16> {
    (PORT_MIN..=PORT_MAX)
        .filter(|p| !taken.contains(p) && !exclude.contains(p))
        .take(n)
        .collect()
}

/// Options for the interactive port prompt. The project's own port comes
/// first when it is still free — kept even outside PORT_MIN..=PORT_MAX, so
/// manually provisioned projects (e.g. one on 3000) can keep it — followed
/// by the nearest free in-range ports.
pub fn prompt_options(taken: &BTreeSet<u16>, exclude: &[u16], own: Option<u16>) -> Vec<u16> {
    let mut options = Vec::new();
    if let Some(p) = own
        && !taken.contains(&p)
        && !exclude.contains(&p)
    {
        options.push(p);
    }
    for p in nearest_free(taken, exclude, PORT_CHOICES) {
        if !options.contains(&p) {
            options.push(p);
        }
    }
    options
}

/// Listening ports parsed from `ss -tlnH` output (4th column = local address).
pub fn parse_ss_ports(output: &str) -> BTreeSet<u16> {
    output
        .lines()
        .filter_map(|l| l.split_whitespace().nth(3))
        .filter_map(|addr| addr.rsplit(':').next())
        .filter_map(|p| p.parse::<u16>().ok())
        .collect()
}

/// Host ports published by containers, parsed from
/// `docker ps --format '{{.Ports}}'` output like `127.0.0.1:9111->80/tcp`.
pub fn parse_docker_ports(output: &str) -> BTreeSet<u16> {
    let mut ports = BTreeSet::new();
    for token in output.split([',', ' ']) {
        if let Some((host, _)) = token.split_once("->")
            && let Some(p) = host.rsplit(':').next()
                && let Ok(p) = p.parse::<u16>() {
                    ports.insert(p);
                }
    }
    ports
}

/// APP_PORT/VITE_PORT values claimed in a .env text (stopped stacks still
/// own their port).
pub fn parse_env_claims(content: &str) -> BTreeSet<u16> {
    let mut ports = BTreeSet::new();
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        for key in ["APP_PORT", "VITE_PORT", "APP_DEV_PORT"] {
            if let Some(v) = line.strip_prefix(&format!("{key}="))
                && let Ok(p) = v.trim().trim_matches('"').parse::<u16>() {
                    ports.insert(p);
                }
        }
    }
    ports
}

/// Ports currently unavailable to a new project: live TCP listeners,
/// docker-published host ports, and ports claimed in other projects' `.env`
/// files under the personal dir. The current project's own ports are removed
/// from the set so a re-run keeps them.
pub fn scan_taken(personal_dir: &str, project_dir: &str) -> BTreeSet<u16> {
    let mut taken = BTreeSet::new();

    if let Ok(out) = Command::new("ss").args(["-tlnH"]).output() {
        taken.extend(parse_ss_ports(&String::from_utf8_lossy(&out.stdout)));
    }
    if let Ok(out) = Command::new("docker")
        .args(["ps", "--format", "{{.Ports}}"])
        .output()
    {
        taken.extend(parse_docker_ports(&String::from_utf8_lossy(&out.stdout)));
    }

    // Claims from sibling projects (a stopped stack still owns its port).
    if let Ok(entries) = std::fs::read_dir(personal_dir) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if dir == std::path::Path::new(project_dir) {
                continue;
            }
            if let Ok(content) = std::fs::read_to_string(dir.join(".env")) {
                taken.extend(parse_env_claims(&content));
            }
        }
    }

    // This project's own ports stay available to itself (stable re-runs).
    if let Ok(content) = std::fs::read_to_string(format!("{project_dir}/.env")) {
        for p in parse_env_claims(&content) {
            taken.remove(&p);
        }
    }

    taken
}

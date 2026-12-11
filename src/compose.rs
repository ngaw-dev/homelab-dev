//! Parsing and rewriting of a standalone app's own docker-compose.yml.
//!
//! Standalone stacks (Blinko-style upstream images) come with the compose
//! file already written by the app vendor; this module reads its `ports:`
//! mappings, rewrites host bindings to `127.0.0.1` (the edge nginx is the
//! only public entry point) and remaps host ports that are not free to the
//! nearest free port — no prompting.

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use serde_yaml::Value;

/// One `ports:` entry of a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortMapping {
    /// Host side of the mapping (may carry an IP prefix).
    pub host: String,
    /// Container side of the mapping.
    pub container: String,
}

impl PortMapping {
    /// The host port as a number; `None` for variable/invalid hosts
    /// (left untouched by the rewrite).
    pub fn host_port(&self) -> Option<u16> {
        self.host.rsplit(':').next().and_then(|p| p.parse().ok())
    }
}

/// A `ports:` entry as it appears in the YAML: a string ("127.0.0.1:9111:1111",
/// "9111:1111", "1111"), a bare number (1111) or a short-form map
/// ({target, published}).
fn parse_port_entry(v: &Value) -> Option<PortMapping> {
    match v {
        Value::String(s) => parse_port_string(s).map(|(host, container)| PortMapping {
            host,
            container,
        }),
        Value::Number(n) => parse_port_string(&n.to_string()).map(|(host, container)| {
            PortMapping { host, container }
        }),
        Value::Mapping(m) => {
            // Short syntax map: {target: 1111, published: "9111", host_ip?}.
            let get = |k: &str| {
                m.get(Value::String(k.into()))
                    .and_then(|v| match v {
                        Value::Number(n) => Some(n.to_string()),
                        Value::String(s) => Some(s.clone()),
                        _ => None,
                    })
                    .filter(|s| !s.is_empty())
            };
            let container = get("target")?;
            let host = get("published").unwrap_or_else(|| container.clone());
            let host = match get("host_ip") {
                Some(ip) => format!("{ip}:{host}"),
                None => host,
            };
            Some(PortMapping { host, container })
        }
        _ => None,
    }
}

/// A `"<host>:<container>"`, `"<ip>:<host>:<container>"` or bare
/// `"<container>"` string (host defaults to the same port).
fn parse_port_string(s: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    match parts.len() {
        1 => Some((s.trim().into(), s.trim().into())),
        2 => Some((parts[0].into(), parts[1].into())),
        3 => Some((format!("{}:{}", parts[0], parts[1]), parts[2].into())),
        _ => None,
    }
}

/// All `ports:` mappings across the services, in file order (top-level
/// `services:` iteration order is preserved by serde_yaml).
pub fn port_mappings(doc: &Value) -> Vec<PortMapping> {
    let Some(services) = doc
        .get("services")
        .and_then(|s| s.as_mapping())
        .map(|m| m.values().collect::<Vec<_>>())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for svc in services {
        if let Some(ports) = svc.get("ports").and_then(|p| p.as_sequence()) {
            for entry in ports {
                if let Some(m) = parse_port_entry(entry) {
                    out.push(m);
                }
            }
        }
    }
    out
}

/// True when any service carries a `build:` section — those stacks need
/// `docker compose up -d --build`, image-only ones just `up -d`.
pub fn has_build(doc: &Value) -> bool {
    doc.get("services")
        .and_then(|s| s.as_mapping())
        .map(|m| m.values().any(|v| v.get("build").is_some()))
        .unwrap_or(false)
}

/// Resolve host ports for the actionable mappings (those whose host port
/// parses): each keeps its port when free, otherwise it silently moves to
/// the nearest free port in 9100–9999. Later mappings in the same file see
/// earlier assignments as taken.
///
/// Returns `None` per non-actionable mapping (variable host port) and the
/// resolved port for the rest, aligned with `mappings`.
pub fn resolve_ports(
    mappings: &[PortMapping],
    taken: &BTreeSet<u16>,
) -> (Vec<Option<u16>>, Vec<usize>) {
    let mut resolved = vec![None; mappings.len()];
    let mut changed = Vec::new();
    let mut taken = taken.clone();

    for (i, m) in mappings.iter().enumerate() {
        let Some(host_port) = m.host_port() else {
            continue;
        };
        let chosen = if !taken.contains(&host_port) {
            host_port
        } else if let Some(free) = first_free(&taken, &resolved) {
            free
        } else {
            // No port left in the range: keep the original mapping and let
            // `docker compose up` surface the conflict.
            host_port
        };
        if chosen != host_port {
            changed.push(i);
        }
        taken.insert(chosen);
        resolved[i] = Some(chosen);
    }
    (resolved, changed)
}

fn first_free(taken: &BTreeSet<u16>, exclude: &[Option<u16>]) -> Option<u16> {
    (crate::ports::PORT_MIN..=crate::ports::PORT_MAX)
        .find(|p| !taken.contains(p) && !exclude.contains(&Some(*p)))
}

/// Rewrite the compose file so every actionable `ports:` entry becomes the
/// short string form `"127.0.0.1:<host>:<container>"` with the resolved
/// host port. Textual (not a YAML round-trip) so the file keeps the
/// author's formatting and comments everywhere else. Non-actionable entries
/// (variable host ports) and long-form map entries are left untouched.
pub fn rewrite_ports(
    content: &str,
    mappings: &[PortMapping],
    resolved: &[Option<u16>],
) -> Result<String> {
    if mappings.len() != resolved.len() {
        bail!("internal: mappings/resolved length mismatch");
    }
    let mut out_lines: Vec<String> = Vec::new();
    // Indent of the currently open `ports:` key; None when closed.
    let mut active_ports: Option<usize> = None;
    let mut idx = 0usize;
    let mut lines = content.lines().peekable();

    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let is_list_item = trimmed.starts_with('-') && trimmed != "-";
        let is_key = trimmed.ends_with(':')
            && !trimmed.starts_with('-')
            && trimmed
                .trim_end_matches(':')
                .chars()
                .all(|c| c.is_alphanumeric() || "-_.".contains(c));

        // A key line closes any open ports block at its level or shallower.
        if is_key {
            if let Some(p_indent) = active_ports
                && indent <= p_indent
            {
                active_ports = None;
            }
            if trimmed == "ports:" {
                if trimmed[..trimmed.len() - 1].contains('[') || line.contains('[') {
                    bail!(
                        "inline `ports: [...]` list is not supported — expand it to one entry per line"
                    );
                }
                active_ports = Some(indent);
            }
            out_lines.push(line.to_string());
            continue;
        }

        // Inside a ports block: list items are the mappings (compact
        // `- x` at the key's own indent or indented `- x`).
        if let Some(p_indent) = active_ports
            && is_list_item
            && indent >= p_indent
        {
            if idx >= mappings.len() {
                bail!("more ports entries found in the text than parsed from YAML");
            }
            // Long-form map item (`- target: 1111` + continuation lines):
            // the whole item is consumed; non-actionable items are kept
            // as-is (variable host port).
            let is_map_item = trimmed
                .strip_prefix('-')
                .is_some_and(|rest| rest.trim_start().split(':').next().is_some_and(|k| {
                    ["target", "published", "mode", "host_ip", "protocol"]
                        .contains(&k.trim())
                }));
            if is_map_item {
                let mut block = vec![line.to_string()];
                while let Some(next) = lines.peek() {
                    let n_trim = next.trim_start();
                    let n_indent = next.len() - n_trim.len();
                    if n_indent > indent && !n_trim.is_empty() {
                        block.push(lines.next().unwrap().to_string());
                    } else {
                        break;
                    }
                }
                if let Some(port) = resolved[idx] {
                    let bullet = &block[0][..block[0].find('-').unwrap() + 1];
                    out_lines.push(format!(
                        "{} \"127.0.0.1:{}:{}\"",
                        bullet, port, mappings[idx].container
                    ));
                } else {
                    out_lines.extend(block);
                }
                idx += 1;
                continue;
            }
            match resolved[idx] {
                Some(port) => {
                    let prefix_len = line.find('-').map(|i| i + 1).unwrap_or(indent);
                    let bullet = &line[..prefix_len];
                    out_lines.push(format!(
                        "{} \"127.0.0.1:{}:{}\"",
                        bullet, port, mappings[idx].container
                    ));
                }
                // Non-actionable (variable host port): keep as-is.
                None => out_lines.push(line.to_string()),
            }
            idx += 1;
            continue;
        }

        // Any other line at or above the ports key's indent closes it.
        if let Some(p_indent) = active_ports
            && !trimmed.is_empty()
            && indent <= p_indent
        {
            active_ports = None;
        }
        out_lines.push(line.to_string());
    }
    if idx != mappings.len() {
        bail!(
            "could not locate all {} ports entries in the compose text (found {idx})",
            mappings.len()
        );
    }
    let mut out = out_lines.join("\n");
    if content.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/// Load a compose document, with a helpful error when it does not parse.
pub fn parse(content: &str) -> Result<Value> {
    serde_yaml::from_str(content).with_context(|| "docker-compose.yml is not valid YAML")
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLINKO: &str = r#"services:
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

  postgres:
    image: postgres:17
    ports:
      - "5432:5432"
"#;

    fn mappings(content: &str) -> Vec<PortMapping> {
        port_mappings(&parse(content).unwrap())
    }

    #[test]
    fn parses_string_port_forms() {
        let doc = parse(
            "services:\n  a:\n    ports:\n      - '127.0.0.1:9111:1111'\n      - \"9112:1112\"\n      - 1113\n",
        )
        .unwrap();
        let m = port_mappings(&doc);
        assert_eq!(
            m,
            vec![
                PortMapping { host: "127.0.0.1:9111".into(), container: "1111".into() },
                PortMapping { host: "9112".into(), container: "1112".into() },
                PortMapping { host: "1113".into(), container: "1113".into() },
            ]
        );
    }

    #[test]
    fn parses_map_port_form() {
        let doc = parse(
            "services:\n  a:\n    ports:\n      - target: 1111\n        published: '9111'\n        mode: host\n",
        )
        .unwrap();
        let m = port_mappings(&doc);
        assert_eq!(
            m,
            vec![PortMapping { host: "9111".into(), container: "1111".into() }]
        );
    }

    #[test]
    fn has_build_detection() {
        assert!(has_build(
            &parse("services:\n  a:\n    build: .\n    ports:\n      - 1111\n").unwrap()
        ));
        assert!(!has_build(&parse(BLINKO).unwrap()));
    }

    #[test]
    fn resolve_keeps_free_ports() {
        let m = mappings(BLINKO);
        let taken = BTreeSet::from([9990]);
        let (resolved, changed) = resolve_ports(&m, &taken);
        assert_eq!(resolved, vec![Some(1111), Some(5432)]);
        assert!(changed.is_empty());
    }

    #[test]
    fn resolve_remaps_taken_ports_silently() {
        let m = mappings(BLINKO);
        let taken = BTreeSet::from([1111, 5432]);
        let (resolved, changed) = resolve_ports(&m, &taken);
        assert_eq!(resolved, vec![Some(9100), Some(9101)]);
        assert_eq!(changed, vec![0, 1]);
    }

    #[test]
    fn resolve_marks_variable_host_ports_none() {
        let content = "services:\n  a:\n    ports:\n      - \"${WEB_PORT}:3000\"\n      - '2222:2222'\n";
        let m = mappings(content);
        let (resolved, changed) = resolve_ports(&m, &BTreeSet::new());
        assert_eq!(resolved, vec![None, Some(2222)]);
        assert!(changed.is_empty());
    }

    #[test]
    fn rewrite_pins_loopback_and_preserves_rest() {
        let m = mappings(BLINKO);
        let (resolved, _) = resolve_ports(&m, &BTreeSet::new());
        let out = rewrite_ports(BLINKO, &m, &resolved).unwrap();
        assert!(out.contains("- \"127.0.0.1:1111:1111\""));
        assert!(out.contains("- \"127.0.0.1:5432:5432\""));
        // Comments, env entries and volumes survive untouched.
        assert!(out.contains("image: blinkospace/blinko:latest"));
        assert!(out.contains("- JWT_SECRET=changeme"));
        assert!(out.contains("- ./data:/app/data"));
        assert!(out.contains("restart: unless-stopped"));
    }

    #[test]
    fn rewrite_is_idempotent() {
        let m = mappings(BLINKO);
        let (resolved, _) = resolve_ports(&m, &BTreeSet::new());
        let once = rewrite_ports(BLINKO, &m, &resolved).unwrap();
        let m2 = mappings(&once);
        let (r2, changed) = resolve_ports(&m2, &BTreeSet::new());
        assert!(changed.is_empty());
        assert_eq!(r2, resolved);
        assert_eq!(rewrite_ports(&once, &m2, &r2).unwrap(), once);
    }

    #[test]
    fn rewrite_remaps_conflicting_ports() {
        let m = mappings(BLINKO);
        let (resolved, _) = resolve_ports(&m, &BTreeSet::from([1111]));
        let out = rewrite_ports(BLINKO, &m, &resolved).unwrap();
        assert!(out.contains("- \"127.0.0.1:9100:1111\""));
        assert!(out.contains("- \"127.0.0.1:5432:5432\""));
    }

    #[test]
    fn rewrite_handles_compact_dash_indent() {
        let content = "services:\n  a:\n    ports:\n    - '1111:1111'\n    restart: always\n";
        let m = mappings(content);
        let (resolved, _) = resolve_ports(&m, &BTreeSet::new());
        let out = rewrite_ports(content, &m, &resolved).unwrap();
        assert!(out.contains("- \"127.0.0.1:1111:1111\""));
        assert!(out.contains("restart: always"));
    }

    #[test]
    fn rewrite_collapses_map_items_to_short_form() {
        let content = "services:\n  a:\n    ports:\n      - target: 1111\n        published: '9111'\n        mode: host\n    restart: always\n";
        let m = mappings(content);
        let (resolved, _) = resolve_ports(&m, &BTreeSet::new());
        let out = rewrite_ports(content, &m, &resolved).unwrap();
        assert!(out.contains("- \"127.0.0.1:9111:1111\""));
        assert!(!out.contains("target:"));
        assert!(out.contains("restart: always"));
    }

    #[test]
    fn rewrite_leaves_variable_host_ports_alone() {
        let content = "services:\n  a:\n    ports:\n      - \"${WEB_PORT}:3000\"\n      - '2222:2222'\n";
        let m = mappings(content);
        let (resolved, _) = resolve_ports(&m, &BTreeSet::new());
        let out = rewrite_ports(content, &m, &resolved).unwrap();
        assert!(out.contains("- \"${WEB_PORT}:3000\""));
        assert!(out.contains("- \"127.0.0.1:2222:2222\""));
    }

    #[test]
    fn rewrite_rejects_inline_ports_list() {
        let content = "services:\n  a:\n    ports: [\"1111:1111\"]\n";
        let m = mappings(content);
        let (resolved, _) = resolve_ports(&m, &BTreeSet::new());
        assert!(rewrite_ports(content, &m, &resolved).is_err());
    }
}

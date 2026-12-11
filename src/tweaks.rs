//! Automated app-code tweaks — the former "Manual app tweaks" follow-ups,
//! applied as idempotent file patches. Every patch backs the file up to
//! `<path>.bak` first (same convention as `.env.bak`) and re-running is a
//! no-op once the tweak is in place.
//!
//! Patches are deliberately conservative: each one looks for a known anchor
//! in the file and reports `Skipped` (surfaced as a manual follow-up) when
//! the file's shape does not match — the tool never guesses at app code.

use crate::config::{Answers, Stack};
use anyhow::Result;
use serde_json::Value;

/// Result of one tweak after execution.
#[derive(Debug)]
pub struct Tweak {
    pub name: String,
    pub status: Status,
}

#[derive(Debug)]
pub enum Status {
    /// File changed (backup written to `<path>.bak`).
    Patched,
    /// File already carries the tweak.
    Unchanged,
    /// Could not be applied — surfaced as a manual follow-up.
    Skipped(String),
}

/// One-line description of what the patch step touches, for plan/dry-run
/// output.
pub fn description(a: &Answers) -> String {
    match a.stack {
        Stack::Nextjs => "Patch next.config.* (output + allowedDevOrigins) and package.json (dev + build/start orchestration scripts)"
        .into(),
        Stack::Laravel => {
            "Patch vite.config.js (HMR server block) and bootstrap/app.php (trustProxies)".into()
        }
        Stack::Standalone => "No app-code tweaks for standalone stacks".into(),
    }
}

/// Apply every stack-appropriate tweak, returning one outcome each.
pub fn apply(a: &Answers) -> Vec<Tweak> {
    match a.stack {
        Stack::Nextjs => vec![
            patch_file(a, "next.config.*", next_config_candidates(), |c| {
                next_config(&c, &a.dev_fqn())
            }),
            patch_file(a, "package.json scripts", ["package.json"].to_vec(), |c| {
                package_json(&c, &a.dev_url())
            }),
        ],
        Stack::Laravel => vec![
            patch_file(a, "vite.config.js", ["vite.config.js"].to_vec(), |c| {
                vite_config(&c, vite_major(&a.project_dir))
            }),
            patch_file(
                a,
                "bootstrap/app.php",
                ["bootstrap/app.php"].to_vec(),
                |c| bootstrap_app(&c),
            ),
        ],
        // Standalone apps ship as images; there is no app code to patch.
        Stack::Standalone => Vec::new(),
    }
}

fn patch_file<F>(a: &Answers, name: &str, candidates: Vec<&str>, patch: F) -> Tweak
where
    F: Fn(String) -> Result<Option<String>>,
{
    let path = candidates
        .iter()
        .map(|c| format!("{}/{}", a.project_dir, c))
        .find(|p| std::path::Path::new(p).exists());
    let Some(path) = path else {
        return Tweak {
            name: name.into(),
            status: Status::Skipped(format!("no {} found in {}", name, a.project_dir)),
        };
    };
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) => {
            return Tweak {
                name: name.into(),
                status: Status::Skipped(format!("cannot read {}: {e}", path)),
            };
        }
    };
    match patch(content.clone()) {
        Ok(None) => Tweak {
            name: name.into(),
            status: Status::Unchanged,
        },
        Ok(Some(patched)) => {
            let backup = format!("{path}.bak");
            if let Err(e) = std::fs::write(&backup, content) {
                return Tweak {
                    name: name.into(),
                    status: Status::Skipped(format!("cannot write backup {backup}: {e}")),
                };
            }
            match std::fs::write(&path, patched) {
                Ok(_) => Tweak {
                    name: name.into(),
                    status: Status::Patched,
                },
                Err(e) => Tweak {
                    name: name.into(),
                    status: Status::Skipped(format!("cannot write {}: {e}", path)),
                },
            }
        }
        Err(e) => Tweak {
            name: name.into(),
            status: Status::Skipped(e.to_string()),
        },
    }
}

// Candidate file names for the Next.js config, in probe order (same list as
// stack detection).
fn next_config_candidates() -> Vec<&'static str> {
    vec![
        "next.config.ts",
        "next.config.mts",
        "next.config.mjs",
        "next.config.js",
    ]
}

/// Insert `output: "standalone"` and `allowedDevOrigins: ["<dev fqn>"]` into
/// the exported config object of next.config.*.
pub fn next_config(content: &str, dev_fqn: &str) -> Result<Option<String>> {
    let need_output = !contains_kv(content, "output");
    let need_origins = !content.contains("allowedDevOrigins");
    if !need_output && !need_origins {
        return Ok(None);
    }
    let Some((line_idx, indent)) = config_anchor(content) else {
        return Err(anyhow::anyhow!(
            "could not find the config object opening (expected `const nextConfig… = {{`, \
             `module.exports = {{` or `export default {{`)"
        ));
    };

    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    let mut insert = Vec::new();
    if need_output {
        insert.push(format!("{indent}  output: \"standalone\","));
    }
    if need_origins {
        insert.push(format!("{indent}  allowedDevOrigins: [\"{dev_fqn}\"],"));
    }
    // Splice after the anchor line.
    let at = line_idx + 1;
    lines.splice(at..at, insert);
    Ok(Some(lines.join("\n") + "\n"))
}

/// The object-opening line of the exported config: the first line that ends
/// with `{` and mentions `nextConfig`, `module.exports` or `export default`.
fn config_anchor(content: &str) -> Option<(usize, String)> {
    for (i, line) in content.lines().enumerate() {
        let trimmed_end = line.trim_end();
        if !trimmed_end.ends_with('{') {
            continue;
        }
        let l = line.trim_start();
        if l.contains("nextConfig")
            || l.contains("module.exports")
            || l.starts_with("export default")
        {
            let indent = line.len() - line.trim_start().len();
            return Some((i, " ".repeat(indent)));
        }
    }
    None
}

/// Add the dev-profile and build/start orchestration scripts to
/// package.json. The `dev` script is the host orchestrator; `dev:server` is
/// the bare `next dev` the container CMD runs — they must stay distinct
/// (see the stack Dockerfile comment). `build` is the full deploy step:
/// build the web image AND recreate the container (build alone leaves the
/// old container serving — the stale-image footgun); `build:server` is the
/// bare `next build` the builder stage runs. Only the create-next-app
/// defaults and the tool's own earlier outputs are ever replaced — a custom
/// pipeline is never clobbered.
pub fn package_json(content: &str, dev_url: &str) -> Result<Option<String>> {
    let mut v: Value = serde_json::from_str(content)
        .map_err(|e| anyhow::anyhow!("package.json is not valid JSON: {e}"))?;
    let obj = v
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("package.json top level is not an object"))?;
    let scripts = obj
        .entry("scripts")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    let scripts = scripts
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("package.json `scripts` is not an object"))?;

    // The tool owns a key only when it holds the create-next-app default,
    // a value the tool itself wrote earlier (upgraded in place on re-runs,
    // like .env upserts), or nothing; anything custom is left alone.
    let owned = |key: &str, ours: &[&str]| {
        let current = scripts.get(key).and_then(|v| v.as_str());
        current.is_none() || ours.contains(&current.unwrap_or_default())
    };

    let mut desired: Vec<(String, String)> = vec![
        (
            "dev".into(),
            format!("docker compose --profile dev up -d dev && echo dev server → {dev_url}"),
        ),
        ("dev:server".into(), "next dev".into()),
        (
            "dev:logs".into(),
            "docker compose --profile dev logs -f dev".into(),
        ),
        (
            "dev:down".into(),
            "docker compose --profile dev down --remove-orphans".into(),
        ),
        ("build:server".into(), "next build".into()),
    ];
    if owned("build", &["next build", "docker compose build web"]) {
        desired.push((
            "build".into(),
            "docker compose build web && docker compose up -d web".into(),
        ));
    }
    if owned("start", &["next start", "docker compose up -d web"]) {
        desired.push(("start".into(), "docker compose up -d web".into()));
    }
    let mut changed = false;
    for (key, value) in desired {
        if scripts.get(key.as_str()) != Some(&Value::String(value.clone())) {
            scripts.insert(key, Value::String(value));
            changed = true;
        }
    }
    if !changed {
        return Ok(None);
    }
    let mut out = serde_json::to_string_pretty(&v)?;
    out.push('\n');
    Ok(Some(out))
}

/// Add the HMR `server` block to vite.config.js (Laravel Vite plugin
/// convention: the dev server must target the public host when the app is
/// reached through the https edge). Vite ≥ 8 wants `ws` instead of the
/// deprecated `hmr` key.
pub fn vite_config(content: &str, vite_major: u32) -> Result<Option<String>> {
    if content.contains("__vite_hmr") || content.contains("const proxied = appUrl") {
        return Ok(None);
    }
    let hmr_key = if vite_major >= 8 { "ws" } else { "hmr" };

    // 1. The helper consts go right before `export default` (or the first
    //    `defineConfig(` when the file has no default export line).
    let anchor_line = content
        .lines()
        .position(|l| l.contains("export default") || l.contains("defineConfig("))
        .ok_or_else(|| anyhow::anyhow!("could not find `export default` / `defineConfig(`"))?;
    let consts = [
        "const appUrl = process.env.APP_URL ? new URL(process.env.APP_URL) : null;".to_string(),
        "const proxied = appUrl?.protocol === 'https:';".to_string(),
        String::new(),
    ];

    // 2. The server entries go inside `defineConfig({ ... })`. Two shapes:
    //    an existing `server: {` block (only the conditional spread is added
    //    — the file's own keys must survive) or none (full block inserted).
    let existing_server = content
        .lines()
        .enumerate()
        .find(|(_, l)| l.trim_start().starts_with("server: {"));
    let hmr_line = format!(
        "    {hmr_key}: {{ host: appUrl.hostname, protocol: 'wss', clientPort: 443, path: '/__vite_hmr' }},"
    );

    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    match existing_server {
        Some((idx, line)) => {
            let indent = " ".repeat(line.len() - line.trim_start().len() + 4);
            let spread = vec![
                format!("{indent}...(proxied && {{"),
                format!("{indent}    allowedHosts: [appUrl.hostname],"),
                format!("{indent}{hmr_line}"),
                format!("{indent}}}),"),
            ];
            let at = idx + 1;
            lines.splice(at..at, spread);
        }
        None => {
            // Insert the full server block right after the defineConfig
            // object opening: the first `{` at or after the anchor line.
            let opener = lines
                .iter()
                .enumerate()
                .skip(anchor_line)
                .find(|(_, l)| l.contains('{'));
            let Some((idx, line)) = opener else {
                return Err(anyhow::anyhow!(
                    "could not find the defineConfig object opening `{{`"
                ));
            };
            let indent = " ".repeat(line.len() - line.trim_start().len() + 4);
            let block = vec![
                format!("{indent}server: {{"),
                format!("{indent}    ...(proxied && {{"),
                format!("{indent}        allowedHosts: [appUrl.hostname],"),
                format!("{indent}        {hmr_line}"),
                format!("{indent}    }}),"),
                format!("{indent}}},"),
            ];
            let at = idx + 1;
            lines.splice(at..at, block);
        }
    }

    lines.splice(anchor_line..anchor_line, consts);
    Ok(Some(lines.join("\n") + "\n"))
}

/// Vite major version from package.json (0 when undetectable → pre-8
/// behaviour: the `hmr` key).
fn vite_major(project_dir: &str) -> u32 {
    let Ok(pkg) = std::fs::read_to_string(format!("{project_dir}/package.json")) else {
        return 0;
    };
    let Ok(v) = serde_json::from_str::<Value>(&pkg) else {
        return 0;
    };
    let raw = v
        .get("devDependencies")
        .and_then(|d| d.get("vite"))
        .or_else(|| v.get("dependencies").and_then(|d| d.get("vite")))
        .and_then(|s| s.as_str());
    match raw {
        Some(s) => s
            .trim_start_matches(['^', '~', 'v', '=', ' '])
            .split('.')
            .next()
            .and_then(|m| m.parse().ok())
            .unwrap_or(0),
        None => 0,
    }
}

/// Add `$middleware->trustProxies(at: '*')` to the Laravel 11+
/// `bootstrap/app.php` middleware block so the app trusts the edge proxy and
/// sees https / real client IPs.
pub fn bootstrap_app(content: &str) -> Result<Option<String>> {
    if content.contains("trustProxies") {
        return Ok(None);
    }
    let Some((idx, line)) = content
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains("->withMiddleware"))
    else {
        return Err(anyhow::anyhow!(
            "could not find `->withMiddleware` (Laravel 11+ bootstrap/app.php shape)"
        ));
    };
    // The block opening `{` is usually on the same line; look a couple of
    // lines ahead when it is not.
    let open_idx = if line.trim_end().ends_with('{') {
        idx
    } else {
        content
            .lines()
            .enumerate()
            .skip(idx)
            .take(3)
            .find(|(_, l)| l.trim_end().ends_with('{'))
            .map(|(i, _)| i)
            .ok_or_else(|| anyhow::anyhow!("`->withMiddleware` block has no opening `{{`"))?
    };
    let indent = {
        let l = &content.lines().nth(open_idx).expect("line exists");
        " ".repeat(l.len() - l.trim_start().len() + 4)
    };
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    lines.splice(
        open_idx + 1..open_idx + 1,
        vec![format!("{indent}$middleware->trustProxies(at: '*');")],
    );
    Ok(Some(lines.join("\n") + "\n"))
}

/// True when `key` appears followed (after spaces) by `:` — a loose but
/// sufficient guard against re-inserting a key that is already configured.
fn contains_kv(content: &str, key: &str) -> bool {
    let mut rest = content;
    while let Some(pos) = rest.find(key) {
        let boundary_before = rest[..pos]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        if boundary_before && rest[pos + key.len()..].trim_start().starts_with(':') {
            return true;
        }
        rest = &rest[pos + key.len()..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZNEXT_CONFIG: &str = r#"import type { NextConfig } from "next";

const nextConfig: NextConfig = {
  /* config options here */
  experimental: {
    agentFeedback: true,
  },
};

export default nextConfig;
"#;

    #[test]
    fn next_config_gets_both_entries() {
        let out = next_config(ZNEXT_CONFIG, "ynext-dev.amolw.fyi")
            .unwrap()
            .unwrap();
        assert!(out.contains(r#"output: "standalone","#));
        assert!(out.contains(r#"allowedDevOrigins: ["ynext-dev.amolw.fyi"]"#));
        // entries land inside the object, before `export default`
        let out_pos = out.find("output:").unwrap();
        assert!(out_pos < out.find("export default").unwrap());
        assert!(out.contains("const nextConfig: NextConfig = {"));
    }

    #[test]
    fn next_config_is_idempotent() {
        let once = next_config(ZNEXT_CONFIG, "x-dev.amolw.fyi")
            .unwrap()
            .unwrap();
        assert!(next_config(&once, "x-dev.amolw.fyi").unwrap().is_none());
    }

    #[test]
    fn next_config_only_adds_whats_missing() {
        let partial = ZNEXT_CONFIG.replace("  /* config options here */", "  output: \"export\",");
        let out = next_config(&partial, "x-dev.amolw.fyi").unwrap().unwrap();
        assert!(out.contains(r#"output: "export","#));
        assert!(out.contains("allowedDevOrigins"));
        assert_eq!(out.matches("output:").count(), 1);
    }

    #[test]
    fn next_config_reports_missing_anchor() {
        assert!(next_config("export default {}", "x").is_err());
    }

    #[test]
    fn package_json_gets_dev_profile_scripts() {
        let pkg = r#"{
  "name": "ynext",
  "scripts": {
    "build": "next build",
    "start": "next start",
    "lint": "eslint"
  },
  "dependencies": {
    "next": "16.5.1"
  }
}
"#;
        let out = package_json(pkg, "https://ynext-dev.amolw.fyi")
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let s = v.get("scripts").unwrap();
        assert_eq!(s.get("dev:server").unwrap(), "next dev");
        assert_eq!(s.get("build:server").unwrap(), "next build");
        assert!(
            s.get("dev")
                .unwrap()
                .as_str()
                .unwrap()
                .contains("https://ynext-dev.amolw.fyi")
        );
        assert_eq!(s.get("build").unwrap(), "docker compose build web && docker compose up -d web");
        assert_eq!(s.get("start").unwrap(), "docker compose up -d web");
        // untouched keys survive, order preserved
        assert_eq!(v.get("name").unwrap(), "ynext");
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys.first(), Some(&"name"));
        assert_eq!(s.get("lint").unwrap(), "eslint");
    }

    #[test]
    fn package_json_never_clobbers_custom_build_pipeline() {
        let pkg = r#"{
  "scripts": {
    "build": "next build --debug && npm run lint",
    "start": "NODE_OPTIONS=--max-old-space-size=4096 next start"
  }
}"#;
        let out = package_json(pkg, "https://x-dev.amolw.fyi")
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let s = v.get("scripts").unwrap();
        // custom pipelines survive; only the in-container helper is added
        assert_eq!(
            s.get("build").unwrap(),
            "next build --debug && npm run lint"
        );
        assert_eq!(
            s.get("start").unwrap(),
            "NODE_OPTIONS=--max-old-space-size=4096 next start"
        );
        assert_eq!(s.get("build:server").unwrap(), "next build");
    }

    #[test]
    fn package_json_upgrades_previous_tool_output() {
        // A project provisioned before build-and-swap: the tool's own prior
        // output is owned and upgraded in place on re-run (the stale-image
        // footgun fix for ynext/znext).
        let pkg = r#"{
  "scripts": {
    "dev": "docker compose --profile dev up -d dev",
    "build": "docker compose build web",
    "start": "docker compose up -d web"
  }
}"#;
        let out = package_json(pkg, "https://x-dev.amolw.fyi")
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let s = v.get("scripts").unwrap();
        assert_eq!(
            s.get("build").unwrap(),
            "docker compose build web && docker compose up -d web"
        );
        assert_eq!(s.get("start").unwrap(), "docker compose up -d web");
    }

    #[test]
    fn package_json_is_idempotent() {
        let pkg = r#"{ "scripts": {} }"#;
        let once = package_json(pkg, "https://x-dev.amolw.fyi")
            .unwrap()
            .unwrap();
        assert!(
            package_json(&once, "https://x-dev.amolw.fyi")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn vite_config_inserts_full_block() {
        let cfg = "import { defineConfig } from 'vite';\nimport laravel from 'laravel-vite-plugin';\n\nexport default defineConfig({\n    plugins: [laravel({ input: ['resources/js/app.js'] })],\n});\n";
        let out = vite_config(cfg, 7).unwrap().unwrap();
        assert!(out.contains("const appUrl = process.env.APP_URL"));
        assert!(out.contains("const proxied = appUrl?.protocol === 'https:'"));
        assert!(out.contains("hmr: { host: appUrl.hostname"));
        assert!(!out.contains("ws: {"));
        // server block inside defineConfig, after the opener
        assert!(out.find("server: {").unwrap() > out.find("defineConfig({").unwrap());
    }

    #[test]
    fn vite_config_uses_ws_on_vite8() {
        let cfg = "export default defineConfig({\n    plugins: [],\n});\n";
        let out = vite_config(cfg, 8).unwrap().unwrap();
        assert!(out.contains("ws: { host: appUrl.hostname"));
        assert!(!out.contains("hmr: {"));
    }

    #[test]
    fn vite_config_extends_existing_server_block() {
        // the ytest shape: a server block with the project's own keys
        let cfg = "export default defineConfig({\n    plugins: [],\n    server: {\n        watch: {\n            ignored: ['**/storage/framework/views/**'],\n        },\n    },\n});\n";
        let out = vite_config(cfg, 8).unwrap().unwrap();
        assert!(out.contains("...(proxied && {"));
        assert!(out.contains("allowedHosts: [appUrl.hostname]"));
        // the project's own watch key survives
        assert!(out.contains("ignored: ['**/storage/framework/views/**']"));
        assert_eq!(out.matches("server: {").count(), 1);
    }

    #[test]
    fn vite_config_is_idempotent() {
        let cfg = "export default defineConfig({\n    plugins: [],\n});\n";
        let once = vite_config(cfg, 7).unwrap().unwrap();
        assert!(vite_config(&once, 7).unwrap().is_none());
    }

    #[test]
    fn bootstrap_app_adds_trust_proxies() {
        let php = "<?php\n\nreturn Application::configure(basePath: __DIR__)\n    ->withRouting(\n        web: __DIR__.'/routes/web.php',\n    )\n    ->withMiddleware(function (Middleware $middleware): void {\n        //\n    })\n    ->withExceptions(function (Exceptions $exceptions): void {\n    })->create();\n";
        let out = bootstrap_app(php).unwrap().unwrap();
        assert!(out.contains("$middleware->trustProxies(at: '*');"));
        let mw = out.find("->withMiddleware").unwrap();
        let tp = out.find("trustProxies").unwrap();
        let close = out.find("})").unwrap();
        assert!(mw < tp && tp < close);
    }

    #[test]
    fn bootstrap_app_is_idempotent() {
        let php = "->withMiddleware(function (Middleware $middleware): void {\n    $middleware->trustProxies(at: '*');\n})";
        assert!(bootstrap_app(php).unwrap().is_none());
    }

    #[test]
    fn bootstrap_app_reports_missing_anchor() {
        assert!(bootstrap_app("<?php return [];").is_err());
    }

    #[test]
    fn contains_kv_matches_object_keys_only() {
        assert!(contains_kv(
            "const output = 1;\ncfg = { output: 'x' };",
            "output"
        ));
        assert!(!contains_kv("const output = 1;", "output"));
        assert!(!contains_kv("outputs: [],", "output"));
    }
}

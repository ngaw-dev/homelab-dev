/// Upsert dotenv keys in `.env` text: replace the FIRST occurrence of each
/// key in place, drop later duplicates (phpdotenv runs in immutable mode, so
/// the first occurrence wins and trailing ones silently never apply), and
/// append keys that are missing. Commented lines and unrelated keys are left
/// untouched.
///
/// Returns the new file content and the removed duplicate lines.
pub fn upsert(content: &str, updates: &[(String, String)]) -> (String, Vec<String>) {
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    let mut removed = Vec::new();

    for (key, value) in updates {
        let rendered = format!("{key}={}", quote_if_needed(value));
        let prefix = format!("{key}=");
        let mut seen = false;
        let mut i = 0;
        while i < lines.len() {
            let trimmed = lines[i].trim_start();
            if !trimmed.starts_with('#') && (trimmed == *key || trimmed.starts_with(&prefix)) {
                if seen {
                    // Second+ occurrence can never take effect: drop it.
                    removed.push(lines.remove(i));
                    continue;
                }
                lines[i] = rendered.clone();
                seen = true;
            }
            i += 1;
        }
        if !seen {
            lines.push(rendered);
        }
    }

    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    (out, removed)
}

/// Value of a single uncommented key in .env text (quotes stripped).
pub fn env_value(content: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    content
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with(&prefix) && !l.starts_with('#'))
        .map(|l| l[prefix.len()..].trim().trim_matches('"').to_string())
}

/// Quote a dotenv value when it would otherwise be mangled: whitespace would
/// split it, `#` would start a comment, `"` would break quoting.
fn quote_if_needed(value: &str) -> String {
    if value.contains([' ', '\t', '#', '"']) || value.contains("${") {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

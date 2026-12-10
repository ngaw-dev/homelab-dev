use std::io::Write;
use std::process::{Command, Stdio};

use crate::generate::Step;
use owo_colors::OwoColorize;

/// A step that failed: description, rendered (masked) command and output.
#[derive(Debug)]
pub struct Failure {
    pub description: String,
    pub command: String,
    pub output: String,
}

/// Run one step, capturing stdout/stderr (command output is only shown when
/// the step fails). Returns captured stdout on success — dynamic steps (the
/// db script) parse credentials out of it.
pub fn run_step(step: &Step, mask: &[String]) -> std::result::Result<String, Failure> {
    let mut cmd = if step.sudo {
        let mut c = Command::new("sudo");
        c.arg(&step.program);
        c
    } else {
        Command::new(&step.program)
    };
    cmd.args(&step.args);
    if let Some(cwd) = &step.cwd {
        cmd.current_dir(cwd);
    }
    for (k, v) in &step.env {
        cmd.env(k, v);
    }

    let child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();

    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            return Err(Failure {
                description: step.description.clone(),
                command: describe_step_masked(step, mask),
                output: format!("failed to spawn {}: {e}", step.program),
            });
        }
    };

    if let Some(payload) = &step.stdin
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin
            .write_all(payload.as_bytes())
            .and_then(|_| stdin.flush())
            .ok();
    }
    drop(child.stdin.take());

    let output = match child.wait_with_output() {
        Ok(out) => out,
        Err(e) => {
            return Err(Failure {
                description: step.description.clone(),
                command: describe_step_masked(step, mask),
                output: format!("failed waiting for {}: {e}", step.program),
            });
        }
    };

    if !output.status.success() {
        let mut captured = String::new();
        if !output.stdout.is_empty() {
            captured.push_str(&format!(
                "stdout:\n{}",
                String::from_utf8_lossy(&output.stdout)
            ));
        }
        if !output.stderr.is_empty() {
            captured.push_str(&format!(
                "stderr:\n{}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        if captured.is_empty() {
            captured = format!("exited with {}", output.status);
        }
        return Err(Failure {
            description: step.description.clone(),
            command: describe_step_masked(step, mask),
            output: captured,
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Human-readable rendering of a step for dry-run output and failure reports.
pub fn describe_step(step: &Step) -> String {
    describe_step_masked(step, &[])
}

/// describe_step with secrets masked (`***`).
pub fn describe_step_masked(step: &Step, mask: &[String]) -> String {
    let mut line = String::new();
    if step.sudo {
        line.push_str("sudo ");
    }
    if let Some(cwd) = &step.cwd {
        line.push_str(&format!("cd {} && ", cwd.bright_blue()));
    }
    line.push_str(&step.program.bright_blue().to_string());
    line.push(' ');
    line.push_str(&shell_join(&step.args));
    if !step.env.is_empty() {
        let names: Vec<&str> = step.env.iter().map(|(k, _)| k.as_str()).collect();
        line.push_str(&format!(
            " {}",
            format!("(env: {})", names.join(",")).dimmed()
        ));
    }
    if let Some(payload) = &step.stdin {
        line.push_str(&format!(
            " <<'EOF'\n{}{}",
            payload.dimmed(),
            "EOF".bright_blue()
        ));
    }
    for secret in mask {
        if !secret.is_empty() {
            line = line.replace(secret.as_str(), "***");
        }
    }
    line
}

fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+".contains(c))
            {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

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

/// Run one step. Captured steps swallow stdout/stderr (shown only on
/// failure) and return stdout; streaming steps (image pulls, builds — the
/// long-running ones) print output live and return an empty string.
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

    if step.stream {
        return run_step_streaming(step, cmd, mask);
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

/// Streaming variant: stdout and stderr are piped and echoed line by line
/// (dimmed, two-space indent) as the command runs — docker pulls/builds
/// write their progress here. A reader thread merges both pipes in real
/// time; the last 40 lines are kept so failures still carry a tail of the
/// output in the summary.
fn run_step_streaming(
    step: &Step,
    mut cmd: Command,
    mask: &[String],
) -> std::result::Result<String, Failure> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Err(Failure {
                description: step.description.clone(),
                command: describe_step_masked(step, mask),
                output: format!("failed to spawn {}: {e}", step.program),
            });
        }
    };
    // Take both pipes before reading so the child never blocks on a full
    // pipe buffer.
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    // One reader thread per pipe; both push lines through the shared
    // collector, so output order reflects real arrival order.
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let tx2 = tx.clone();
    let readers = [
        std::thread::spawn(move || pipe_lines(stdout, &tx)),
        std::thread::spawn(move || pipe_lines(stderr, &tx2)),
    ];

    let mut tail: Vec<String> = Vec::new();
    for line in rx {
        // Docker progress lines end with \r; strip it for clean output.
        let line = line.trim_end_matches('\r');
        let mut masked = line.to_string();
        for secret in mask {
            if !secret.is_empty() {
                masked = masked.replace(secret.as_str(), "***");
            }
        }
        println!("  {}", masked.dimmed());
        let _ = std::io::stdout().flush();
        tail.push(masked);
        if tail.len() > 200 {
            tail.remove(0);
        }
    }
    for r in readers {
        let _ = r.join();
    }

    let status = match child.wait() {
        Ok(s) => s,
        Err(e) => {
            return Err(Failure {
                description: step.description.clone(),
                command: describe_step_masked(step, mask),
                output: format!("failed waiting for {}: {e}", step.program),
            });
        }
    };
    if !status.success() {
        let tail_start = tail.len().saturating_sub(40);
        let output = format!(
            "output (last {} lines shown above in full):\n{}",
            tail.len() - tail_start,
            tail[tail_start..].join("\n")
        );
        return Err(Failure {
            description: step.description.clone(),
            command: describe_step_masked(step, mask),
            output,
        });
    }
    Ok(String::new())
}

/// Send each line of the pipe (and any trailing partial line) through the
/// channel; `\r`-separated progress sub-lines are split too, so docker
/// pull progress refreshes appear as separate lines.
fn pipe_lines<R: std::io::Read>(mut pipe: R, tx: &std::sync::mpsc::Sender<String>) {
    let mut buf = String::new();
    let mut raw = Vec::new();
    // Read raw bytes, then split on both \n and \r.
    loop {
        raw.clear();
        match std::io::Read::read_to_end(&mut pipe, &mut raw) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        buf.push_str(&String::from_utf8_lossy(&raw));
        while let Some(pos) = buf.find(['\n', '\r']) {
            let line: String = buf.drain(..=pos).collect();
            let line = line.trim_end_matches(['\n', '\r']);
            if !line.is_empty() && tx.send(line.to_string()).is_err() {
                return;
            }
        }
    }
    if !buf.is_empty() {
        let _ = tx.send(buf.trim_end().to_string());
    }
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

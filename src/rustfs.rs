use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow};
use rand::RngCore;
use rand::rng;

/// Pinned mc (MinIO client) release used when bootstrapping. Works against
/// RustFS for S3 ops and the admin API (user/policy management).
pub const MC_RELEASE: &str = "RELEASE.2025-08-13T08-35-41Z";

/// Root credentials of the shared RustFS, from `~/docker/.env`.
pub struct RootKeys {
    pub access: String,
    pub secret: String,
}

/// Per-project S3 credentials, mirroring the console's 64-hex service keys.
pub struct Keys {
    pub access: String,
    pub secret: String,
}

pub fn generate_keys() -> Keys {
    let mut access = [0u8; 32];
    let mut secret = [0u8; 32];
    rng().fill_bytes(&mut access);
    rng().fill_bytes(&mut secret);
    Keys {
        access: hex(&access),
        secret: hex(&secret),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Bucket-scoped IAM policy: full S3 access to one bucket and its objects,
/// nothing else. `mc admin policy create` reads this from a file (stdin is
/// not supported).
pub fn bucket_policy(bucket: &str) -> String {
    let mut s = String::from(
        "{\"Version\":\"2012-10-17\",\"Statement\":[{\"Effect\":\"Allow\",\"Action\":[\"s3:*\"],\"Resource\":[",
    );
    s.push_str(&format!("\"arn:aws:s3:::{bucket}\""));
    s.push(',');
    s.push_str(&format!("\"arn:aws:s3:::{bucket}/*\""));
    s.push_str("]}]}");
    s
}

/// Download URL of the pinned mc release for a linux arch (None elsewhere).
pub fn mc_release_url(arch: &str) -> Option<String> {
    let cpu = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        _ => return None,
    };
    Some(format!(
        "https://github.com/minio/mc/releases/download/{MC_RELEASE}/mc.linux-{cpu}.{MC_RELEASE}"
    ))
}

/// Parse the shared root credentials from the `~/docker/.env` content.
pub fn parse_rustfs_root(content: &str) -> Option<RootKeys> {
    let value = |key: &str| -> Option<String> {
        let prefix = format!("{key}=");
        content
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with(&prefix) && !l.starts_with('#'))
            .map(|l| {
                l[prefix.len()..]
                    .trim()
                    .trim_matches('\'')
                    .trim_matches('"')
                    .to_string()
            })
            .filter(|v| !v.is_empty())
    };
    Some(RootKeys {
        access: value("RUSTFS_ACCESS_KEY")?,
        secret: value("RUSTFS_SECRET_KEY")?,
    })
}

/// Is an `mc` client usable on PATH?
pub fn mc_available() -> bool {
    Command::new("mc")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Download the pinned mc release to `dest` (e.g. `~/.local/bin/mc`).
pub fn install_mc(dest: &str) -> Result<()> {
    let url = mc_release_url(std::env::consts::ARCH)
        .ok_or_else(|| anyhow!("no mc release for arch {}", std::env::consts::ARCH))?;
    if let Some(parent) = std::path::Path::new(dest).parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let status = Command::new("curl")
        .args(["-fsSL", "-o", dest, &url])
        .status()
        .context("cannot run curl to download mc")?;
    if !status.success() {
        return Err(anyhow!("curl failed to download {url}"));
    }
    let chmod = Command::new("chmod").args(["+x", dest]).status()?;
    if !chmod.success() {
        return Err(anyhow!("cannot chmod +x {dest}"));
    }
    Ok(())
}

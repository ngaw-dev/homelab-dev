use homelab_dev::env_file::{env_value, upsert};

fn updates(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn replaces_first_occurrence_in_place() {
    let env = "APP_NAME=Laravel\nAPP_PORT=8081\nAPP_ENV=local\n";
    let (out, removed) = upsert(env, &updates(&[("APP_PORT", "9100")]));
    assert_eq!(out, "APP_NAME=Laravel\nAPP_PORT=9100\nAPP_ENV=local\n");
    assert!(removed.is_empty());
}

#[test]
fn later_duplicates_are_removed() {
    // The ztest footgun: appended FILESYSTEM_DISK=s3 after the stock
    // FILESYSTEM_DISK=local — first occurrence wins, so the app ran on local.
    let env = "FILESYSTEM_DISK=local\nAPP_KEY=abc\nFILESYSTEM_DISK=s3\n";
    let (out, removed) = upsert(env, &updates(&[("FILESYSTEM_DISK", "s3")]));
    assert_eq!(out, "FILESYSTEM_DISK=s3\nAPP_KEY=abc\n");
    assert_eq!(removed, vec!["FILESYSTEM_DISK=s3".to_string()]);
}

#[test]
fn missing_keys_are_appended() {
    let env = "APP_NAME=Laravel\n";
    let (out, removed) = upsert(
        env,
        &updates(&[("APP_PORT", "9100"), ("VITE_PORT", "9101")]),
    );
    assert_eq!(out, "APP_NAME=Laravel\nAPP_PORT=9100\nVITE_PORT=9101\n");
    assert!(removed.is_empty());
}

#[test]
fn commented_lines_are_ignored_but_preserved() {
    let env = "#APP_PORT=1111\nAPP_PORT=2222\n";
    let (out, _) = upsert(env, &updates(&[("APP_PORT", "9100")]));
    assert_eq!(out, "#APP_PORT=1111\nAPP_PORT=9100\n");
}

#[test]
fn commented_line_is_not_replaced_and_key_is_appended() {
    let env = "#APP_PORT=1111\n";
    let (out, removed) = upsert(env, &updates(&[("APP_PORT", "9100")]));
    assert_eq!(out, "#APP_PORT=1111\nAPP_PORT=9100\n");
    assert!(removed.is_empty());
}

#[test]
fn unrelated_keys_and_comments_survive() {
    let env = "# app\nAPP_NAME=\"My App\"\n\nAPP_DEBUG=true\n";
    let (out, _) = upsert(env, &updates(&[("VITE_PORT", "9101")]));
    assert!(out.contains("# app"));
    assert!(out.contains("APP_NAME=\"My App\""));
    assert!(out.contains("\n\n"));
    assert!(out.contains("APP_DEBUG=true"));
    assert!(out.contains("VITE_PORT=9101"));
}

#[test]
fn bare_key_line_is_replaced() {
    let env = "APP_PORT\n";
    let (out, _) = upsert(env, &updates(&[("APP_PORT", "9100")]));
    assert_eq!(out, "APP_PORT=9100\n");
}

#[test]
fn key_prefixes_are_not_confused() {
    let env = "APP_PORTX=1\nAPP_PORTS=2\n";
    let (out, _) = upsert(env, &updates(&[("APP_PORT", "9100")]));
    assert!(out.contains("APP_PORTX=1"));
    assert!(out.contains("APP_PORTS=2"));
    assert!(out.contains("APP_PORT=9100"));
}

#[test]
fn values_with_spaces_are_quoted() {
    let (out, _) = upsert("", &updates(&[("MAIL_FROM_NAME", "${APP_NAME}")]));
    assert_eq!(out, "MAIL_FROM_NAME=\"${APP_NAME}\"\n");

    let (out, _) = upsert("", &updates(&[("X", "a b")]));
    assert_eq!(out, "X=\"a b\"\n");

    // Values without special characters stay bare.
    let (out, _) = upsert("", &updates(&[("DB_PASSWORD", "ab+/=12")]));
    assert_eq!(out, "DB_PASSWORD=ab+/=12\n");
}

#[test]
fn hash_in_value_is_quoted_to_avoid_comment() {
    let (out, _) = upsert("", &updates(&[("X", "a#b")]));
    assert_eq!(out, "X=\"a#b\"\n");
}

#[test]
fn empty_value_writes_bare_key() {
    let (out, _) = upsert("DB_PASSWORD=old\n", &updates(&[("DB_PASSWORD", "")]));
    assert_eq!(out, "DB_PASSWORD=\n");
}

#[test]
fn trailing_newline_is_added_exactly_once() {
    let (out, _) = upsert("A=1", &updates(&[("B", "2")]));
    assert_eq!(out, "A=1\nB=2\n");
    let (out, _) = upsert("A=1\n", &updates(&[("B", "2")]));
    assert_eq!(out, "A=1\nB=2\n");
}

#[test]
fn multiple_updates_in_one_pass() {
    let env = "APP_PORT=8081\nAPP_URL=http://localhost\nDB_PASSWORD=old\nDB_PASSWORD=old2\n";
    let (out, removed) = upsert(
        env,
        &updates(&[("APP_PORT", "9100"), ("APP_URL", "https://x.amolw.fyi")]),
    );
    assert_eq!(
        out,
        "APP_PORT=9100\nAPP_URL=https://x.amolw.fyi\nDB_PASSWORD=old\nDB_PASSWORD=old2\n"
    );
    assert!(removed.is_empty());

    // And now the db password dedupes.
    let (out, removed) = upsert(&out, &updates(&[("DB_PASSWORD", "new")]));
    assert_eq!(
        out,
        "APP_PORT=9100\nAPP_URL=https://x.amolw.fyi\nDB_PASSWORD=new\n"
    );
    assert_eq!(removed, vec!["DB_PASSWORD=old2".to_string()]);
}

#[test]
fn env_value_reads_unquoted_and_quoted() {
    let env = "APP_PORT=9111\nVITE_PORT=\"9112\"\n#APP_PORT=1\nAPP_PORTX=2\n";
    assert_eq!(env_value(env, "APP_PORT"), Some("9111".to_string()));
    assert_eq!(env_value(env, "VITE_PORT"), Some("9112".to_string()));
    assert_eq!(env_value(env, "APP_PORTX"), Some("2".to_string()));
    assert_eq!(env_value(env, "MISSING"), None);
}

#[test]
fn env_value_ignores_comments_and_prefixes() {
    let env = "#REDIS_PASSWORD=x\nREDIS_PASSWORDX=y\n";
    assert_eq!(env_value(env, "REDIS_PASSWORD"), None);
}

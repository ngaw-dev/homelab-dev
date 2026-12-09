use std::collections::BTreeSet;

use homelab_dev::ports::{
    nearest_free, parse_docker_ports, parse_env_claims, parse_ss_ports, PORT_CHOICES, PORT_MAX,
    PORT_MIN,
};

#[test]
fn nearest_free_scans_upward_from_range_start() {
    let mut taken = BTreeSet::new();
    for p in [9100, 9101, 9111, 9112, 9200, 9800] {
        taken.insert(p);
    }
    let free = nearest_free(&taken, &[], PORT_CHOICES);
    assert_eq!(free, vec![9102, 9103, 9104, 9105, 9106]);
}

#[test]
fn nearest_free_honours_exclusions() {
    let taken = BTreeSet::from([9100, 9101]);
    let free = nearest_free(&taken, &[9102, 9104], 5);
    assert_eq!(free, vec![9103, 9105, 9106, 9107, 9108]);
}

#[test]
fn nearest_free_stays_in_range_and_shrinks() {
    // Everything below 9999 taken: only 9999 remains.
    let taken: BTreeSet<u16> = (PORT_MIN..PORT_MAX).collect();
    assert_eq!(nearest_free(&taken, &[], 5), vec![PORT_MAX]);

    let all: BTreeSet<u16> = (PORT_MIN..=PORT_MAX).collect();
    assert!(nearest_free(&all, &[], 5).is_empty());
}

#[test]
fn parse_ss_handles_ipv4_ipv6_and_wildcard() {
    let out = "\
LISTEN 0 5 127.0.0.1:9111 0.0.0.0:*
LISTEN 0 128 0.0.0.0:9800 0.0.0.0:*
LISTEN 0 5 [::]:6379 [::]:*
LISTEN 0 5 *:80 *:*
LISTEN 0 5 100.100.249.0:443
";
    let ports = parse_ss_ports(out);
    for p in [9111, 9800, 6379, 80, 443] {
        assert!(ports.contains(&p), "missing {p}");
    }
    assert_eq!(ports.len(), 5);
}

#[test]
fn parse_ss_ignores_garbage() {
    let ports = parse_ss_ports("something entirely different\n\n");
    assert!(ports.is_empty());
}

#[test]
fn parse_docker_published_ports() {
    let out = "127.0.0.1:9111->80/tcp, 127.0.0.1:9112->5173/tcp\n0.0.0.0:9800->8080/tcp, [::]:9800->8080/tcp\n9000/tcp, 1025/tcp\n";
    let ports = parse_docker_ports(out);
    assert_eq!(ports, BTreeSet::from([9111, 9112, 9800]));
}

#[test]
fn parse_env_claims_reads_both_port_keys() {
    let env = "APP_PORT=9111\nVITE_PORT=9112\n#APP_PORT=1\nAPP_PORTX=3\nAPP_PORT=\"9113\"\n";
    let claims = parse_env_claims(env);
    assert_eq!(claims, BTreeSet::from([9111, 9112, 9113]));
}

#[test]
fn parse_env_claims_ignores_invalid_lines() {
    let claims = parse_env_claims("APP_PORT=\nVITE_PORT=abc\nAPP_PORT=-1\n");
    assert!(claims.is_empty());
}

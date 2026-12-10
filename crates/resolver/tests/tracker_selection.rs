use nexum_resolver::torrent::tracker_selection::{EndpointPolicy, select};
use std::net::SocketAddr;

const MAGNET: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";

#[test]
fn indexes_decoded_lowercase_keys_without_reordering_or_normalizing_url_data() {
    let magnet = format!(
        "{MAGNET}&tr=&TR=udp://127.0.0.1:1&tr=https://ignored.invalid&%74r=udp://127.0.0.1:42/a/../%252e%3Fx%3Da+b%26pass%3Dsecret&tr=udp://127.0.0.1:43"
    );
    let tracker = select(&magnet, 2).unwrap();
    assert_eq!(tracker.endpoint(), "127.0.0.1:42".parse().unwrap());
    assert_eq!(
        tracker.identity().info_hash_hex(),
        "0123456789abcdef0123456789abcdef01234567"
    );
    assert_eq!(tracker.url_data(), b"/a/../%2e?x=a+b&pass=secret");
    assert!(!format!("{tracker:?}").contains("secret"));
    assert!(select(&magnet, 0).is_err());
    assert!(select(&magnet, 1).is_err());
    assert!(select(&magnet, 4).is_err());
}

#[test]
fn validates_selected_literal_and_complete_magnet() {
    for input in [
        "udp://localhost:42",
        "udp://127.1:42",
        "udp://0177.0.0.1:42",
        "udp://127.0.0.1:0",
        "udp://127.0.0.1",
        "udp://user%40127.0.0.1:42",
        "udp://127.0.0.1:42/%23fragment",
        "udp://127.0.0.1:42/%252",
        "udp://127.0.0.1:42/%20",
        "udp://127.0.0.1:42/%5C",
        "udp://127.0.0.1:42/é",
        "udp://%5Bfe80::1%2525en0%5D:42",
    ] {
        assert!(
            select(&format!("{MAGNET}&tr={input}"), 0).is_err(),
            "{input}"
        );
    }
    assert!(select(&format!("{MAGNET}&tr=udp://127.0.0.1:42&tr=%xx"), 0).is_err());
    let v6 = select(&format!("{MAGNET}&tr=udp://%5B::1%5D:42%3F"), 0).unwrap();
    assert_eq!(v6.endpoint(), "[::1]:42".parse().unwrap());
    assert_eq!(v6.url_data(), b"?");
}

#[test]
fn counts_tlv_bytes_before_admitting_a_tracker() {
    let accepted = format!("{MAGNET}&tr=udp://127.0.0.1:42/{}", "x".repeat(1091));
    assert_eq!(select(&accepted, 0).unwrap().url_data().len(), 1092);
    assert!(select(&(accepted + "x"), 0).is_err());
}

#[test]
fn applies_separate_exact_allowlists_before_peer_deduplication() {
    let policy = EndpointPolicy::parse(
        "[::ffff:127.0.0.1]:42",
        "127.0.0.1:43, [::1]:44, 127.0.0.1:45, 127.0.0.1:46, 127.0.0.1:47",
    )
    .unwrap();
    assert!(policy.allows_tracker("127.0.0.1:42".parse().unwrap()));
    assert!(!policy.allows_tracker("127.0.0.1:43".parse().unwrap()));
    let candidates = [
        "127.0.0.1:42",
        "127.0.0.1:41",
        "[::ffff:127.0.0.1]:43",
        "127.0.0.1:43",
        "[::1]:44",
        "127.0.0.1:47",
        "127.0.0.1:45",
        "127.0.0.1:46",
    ]
    .map(|x| x.parse().unwrap());
    assert_eq!(
        policy.authorized_peers(candidates),
        ["127.0.0.1:43", "[::1]:44", "127.0.0.1:47", "127.0.0.1:45"]
            .map(|x| x.parse::<SocketAddr>().unwrap())
    );
}

#[test]
fn rejects_invalid_duplicate_and_unbounded_allowlists() {
    for input in [
        "",
        "localhost:42",
        "127.0.0.1:0",
        "0.1.2.3:42",
        "240.0.0.1:42",
        "224.0.0.1:42",
        "[ff02::1]:42",
        "[fe80::1]:42",
        "[::127.0.0.1]:42",
        "[64:ff9b::7f00:1]:42",
        "[64:ff9b:1::1]:42",
        "[2002:7f00:1::1]:42",
        "[2001::1]:42",
        "127.0.0.1:42,[::ffff:127.0.0.1]:42",
    ] {
        assert!(
            EndpointPolicy::parse(input, "127.0.0.1:43").is_err(),
            "{input}"
        );
        assert!(
            EndpointPolicy::parse("127.0.0.1:43", input).is_err(),
            "{input}"
        );
    }
    let entries = (1..=17)
        .map(|port| format!("127.0.0.1:{port}"))
        .collect::<Vec<_>>();
    assert!(EndpointPolicy::parse(&entries[..16].join(","), "127.0.0.1:43").is_ok());
    assert!(EndpointPolicy::parse(&entries.join(","), "127.0.0.1:43").is_err());
}

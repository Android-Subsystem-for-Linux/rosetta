use super::*;
use std::time::Duration;

fn encode_xauth_entry(
    family: u16,
    addr: &[u8],
    number: &[u8],
    name: &[u8],
    data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&family.to_be_bytes());
    for field in [addr, number, name, data] {
        out.extend_from_slice(&(field.len() as u16).to_be_bytes());
        out.extend_from_slice(field);
    }
    out
}

#[cfg(target_os = "linux")]
#[test]
fn parse_local_display_handles_standard_forms_and_rejects_remote_tcp() {
    assert_eq!(parse_local_display(":0"), Some((0, 0)));
    assert_eq!(parse_local_display(":1.2"), Some((1, 2)));
    assert_eq!(parse_local_display("unix:0"), Some((0, 0)));
    assert_eq!(parse_local_display("unix/:3"), Some((3, 0)));
    assert_eq!(parse_local_display("remotehost:0"), None);
    assert_eq!(parse_local_display("127.0.0.1:0.0"), None);
    assert_eq!(parse_local_display("[::1]:0"), None);
    assert_eq!(parse_local_display("bad"), None);
    assert_eq!(parse_local_display(":abc"), None);
}

#[test]
fn parse_xauth_cookies_orders_exact_display_before_wildcard() {
    let mut bytes = encode_xauth_entry(FAMILY_WILD, b"", b"", MIT_MAGIC_COOKIE_1, b"wildcookie");
    bytes.extend_from_slice(&encode_xauth_entry(
        FAMILY_LOCAL,
        b"host",
        b"0",
        MIT_MAGIC_COOKIE_1,
        b"exactcookie0",
    ));
    assert_eq!(
        parse_xauth_cookies(&bytes, 0),
        vec![
            (MIT_MAGIC_COOKIE_1.to_vec(), b"exactcookie0".to_vec()),
            (MIT_MAGIC_COOKIE_1.to_vec(), b"wildcookie".to_vec()),
        ]
    );
    assert_eq!(
        parse_xauth_cookies(&bytes, 1),
        vec![(MIT_MAGIC_COOKIE_1.to_vec(), b"wildcookie".to_vec())]
    );
}

#[test]
fn find_xauth_cookies_returns_all_candidates_in_priority_order() {
    let root = std::env::temp_dir().join(format!("asl-xim-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();

    let older = root.join("xauth_older");
    let newer = root.join("xauth_newer");
    let ignored = root.join("wayland-0");
    fs::write(
        &older,
        encode_xauth_entry(
            FAMILY_LOCAL,
            b"host",
            b"0",
            MIT_MAGIC_COOKIE_1,
            b"old_cookie",
        ),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(20));
    fs::write(
        &newer,
        encode_xauth_entry(FAMILY_WILD, b"", b"0", MIT_MAGIC_COOKIE_1, b"new_cookie"),
    )
    .unwrap();
    fs::write(&ignored, b"not xauth").unwrap();

    let found = find_xauth_cookies_for_display(0, None, Some(&root));
    assert_eq!(
        found,
        vec![
            (MIT_MAGIC_COOKIE_1.to_vec(), b"new_cookie".to_vec()),
            (MIT_MAGIC_COOKIE_1.to_vec(), b"old_cookie".to_vec()),
        ]
    );

    let explicit = root.join("explicit.xauth");
    fs::write(
        &explicit,
        encode_xauth_entry(FAMILY_LOCAL, b"host", b"0", MIT_MAGIC_COOKIE_1, b"explicit"),
    )
    .unwrap();
    assert_eq!(
        find_xauth_cookies_for_display(0, Some(&explicit), Some(&root)),
        vec![
            (MIT_MAGIC_COOKIE_1.to_vec(), b"explicit".to_vec()),
            (MIT_MAGIC_COOKIE_1.to_vec(), b"new_cookie".to_vec()),
            (MIT_MAGIC_COOKIE_1.to_vec(), b"old_cookie".to_vec()),
        ]
    );

    let _ = fs::remove_dir_all(&root);
}

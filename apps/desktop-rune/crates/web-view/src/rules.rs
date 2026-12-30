//! What a page an agent made may not load: anything on this machine or the local network, except
//! the page's own file on the server that holds it.

use std::net::{IpAddr, Ipv4Addr};

use serde_json::{Value, json};

/// Patterns take no `|`, so there is one per shape. The host ends at `:`, `/` or `?`.
const LOCAL: &[&str] = &[
    r"localhost\.?",
    r"[^/?#]*\.localhost\.?",
    r"[^/?#]*\.local\.?",
    r"[^/?#]*\.internal\.?",
    r"[^/?#]*\.ts\.net\.?",
    r"0\.[0-9.]+",
    r"127\.[0-9.]+",
    r"10\.[0-9.]+",
    r"172\.1[6-9]\.[0-9.]+",
    r"172\.2[0-9]\.[0-9.]+",
    r"172\.3[01]\.[0-9.]+",
    r"192\.168\.[0-9.]+",
    r"169\.254\.[0-9.]+",
    r"100\.6[4-9]\.[0-9.]+",
    r"100\.[7-9][0-9]\.[0-9.]+",
    r"100\.1[01][0-9]\.[0-9.]+",
    r"100\.12[0-7]\.[0-9.]+",
    r"\[::[^\]]*\]",
    r"\[f[cd][^\]]*\]",
    r"\[fe[89ab][^\]]*\]",
];

/// The same names, for a browser whose connections the app makes itself.
pub fn is_local_name(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let endings = [".localhost", ".local", ".internal", ".ts.net"];
    host == "localhost" || endings.iter().any(|ending| host.ends_with(ending))
}

/// Whether an address is neither this machine's nor its network's.
pub fn is_outside(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let [first, second, ..] = address.octets();
            let is_shared = first == 100 && (64..128).contains(&second);
            let is_local = address.is_loopback() || address.is_private() || address.is_link_local();
            !(first == 0 || is_shared || is_local || address.is_multicast())
                && !address.is_broadcast()
        }
        IpAddr::V6(address) => match address.segments() {
            // Two ways to write an address of the old kind.
            [0x64, 0xff9b, .., high, low] | [0x2002, high, low, ..] => {
                is_outside(Ipv4Addr::from(u32::from(high) << 16 | u32::from(low)).into())
            }
            // fc00::/7 is private, and fe00::/7 holds the link's own and groups.
            [first, ..] => first != 0 && first < 0xfc00,
        },
    }
}

/// A `WKContentRuleList` source. `page` is the server's address for page files, up to and
/// including the last `/` they all share.
pub fn local_addresses(page: &str) -> String {
    let block = |host: &&str| {
        json!({
            "trigger": { "url-filter": format!(r"^[a-z]+://([^/?#]*@)?{host}[:/?]") },
            "action": { "type": "block" },
        })
    };
    let mut rules: Vec<Value> = LOCAL.iter().map(block).collect();
    rules.push(json!({
        "trigger": { "url-filter": "^file:" },
        "action": { "type": "block" },
    }));
    rules.push(json!({
        "trigger": { "url-filter": format!("^{}", escaped(page)) },
        "action": { "type": "ignore-previous-rules" },
    }));
    Value::from(rules).to_string()
}

fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for letter in text.chars() {
        if !letter.is_ascii_alphanumeric() && !matches!(letter, '/' | ':' | '-' | '_') {
            out.push('\\');
        }
        out.push(letter);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_addresses_are_told_from_outside_ones() {
        let local = [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "100.127.9.9",
            "127.0.0.1",
            "169.254.1.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "224.0.0.251",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "64:ff9b::c0a8:101",
            "2002:7f00:1::",
            "fd00::1",
            "fe80::1",
            "ff02::1",
        ];
        for address in local {
            assert!(!is_outside(address.parse().unwrap()), "{address}");
        }
        let outside = [
            "1.1.1.1",
            "100.63.0.1",
            "100.128.0.1",
            "172.15.0.1",
            "172.32.0.1",
            "192.169.0.1",
            "2606:4700::1111",
            "64:ff9b::101:101",
        ];
        for address in outside {
            assert!(is_outside(address.parse().unwrap()), "{address}");
        }
        for name in ["localhost", "LOCALHOST.", "a.localhost", "printer.local", "a.b.ts.net."] {
            assert!(is_local_name(name), "{name}");
        }
        assert!(!is_local_name("notlocalhost.example"));
    }
}

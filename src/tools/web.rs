// SPDX-License-Identifier: GPL-3.0-or-later

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::OnceLock;

fn static_regex(pattern: &'static str) -> regex::Regex {
    regex::Regex::new(pattern).expect("valid static web regex")
}

// ── Shared HTTP client ────────────────────────────────────────────────────────

fn client_builder() -> reqwest::blocking::ClientBuilder {
    reqwest::blocking::Client::builder()
        .user_agent("ShioRamen/0.1 (local AI assistant)")
        // Disable automatic redirects to prevent SSRF bypass via 302 to private hosts.
        .redirect(reqwest::redirect::Policy::none())
}

/// Build a client that connects to `host` only at the given, already vetted
/// addresses.
pub(crate) fn pinned_client(
    host: &str,
    addrs: &[SocketAddr],
) -> Result<reqwest::blocking::Client, String> {
    client_builder()
        .resolve_to_addrs(host, addrs)
        .build()
        .map_err(|e| format!("failed to initialise HTTP client: {e}"))
}

/// Return the process-wide blocking HTTP client, or an error string if the
/// TLS backend failed to initialise. The client is constructed once and
/// reused; per-request timeouts are set by each call site via
/// `client.get(url).timeout(...)`.
pub(crate) fn http_client() -> Result<&'static reqwest::blocking::Client, String> {
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let built = client_builder()
        .build()
        .map_err(|e| format!("Error: failed to initialise HTTP client: {e}"))?;
    // get_or_init guarantees only one value is stored even under contention;
    // if another thread won the race our `built` is simply dropped.
    Ok(CLIENT.get_or_init(|| built))
}

/// Decode a percent-encoded URL string (e.g. `%2F` -> `/`, `+` -> space).
/// Handles multi-byte UTF-8 sequences correctly.
pub(crate) fn percent_decode(s: &str) -> String {
    let input = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%'
            && i + 2 < input.len()
            && input[i + 1].is_ascii_hexdigit()
            && input[i + 2].is_ascii_hexdigit()
        {
            let hi = (input[i + 1] as char).to_digit(16).unwrap() as u8;
            let lo = (input[i + 2] as char).to_digit(16).unwrap() as u8;
            out.push(hi << 4 | lo);
            i += 3;
        } else if input[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Strip HTML markup from a page, returning readable plain text.
///
/// Strategy:
/// 1. Remove `<script>` and `<style>` blocks with their content entirely.
/// 2. Replace block-level tags with newlines so paragraphs stay separate.
/// 3. Strip all remaining tags.
/// 4. Decode common HTML entities.
/// 5. Collapse runs of whitespace.
///
/// All regexes are compiled once and reused across calls via `OnceLock`.
pub(crate) fn strip_html(html: &str) -> String {
    static RE_SCRIPT: OnceLock<regex::Regex> = OnceLock::new();
    static RE_STYLE: OnceLock<regex::Regex> = OnceLock::new();
    static RE_BLOCK: OnceLock<regex::Regex> = OnceLock::new();
    static RE_TAG: OnceLock<regex::Regex> = OnceLock::new();
    static RE_SPACES: OnceLock<regex::Regex> = OnceLock::new();
    static RE_NEWLINES: OnceLock<regex::Regex> = OnceLock::new();

    let re_script = RE_SCRIPT.get_or_init(|| static_regex(r"(?si)<script[^>]*>.*?</script>"));
    let re_style = RE_STYLE.get_or_init(|| static_regex(r"(?si)<style[^>]*>.*?</style>"));
    let re_block = RE_BLOCK.get_or_init(|| {
        static_regex(
            r"(?i)</?(?:p|div|h[1-6]|li|tr|br|hr|blockquote|pre|article|section|header|footer|nav|main)[^>]*>",
        )
    });
    let re_tag = RE_TAG.get_or_init(|| static_regex(r"<[^>]+>"));
    let re_spaces = RE_SPACES.get_or_init(|| static_regex(r"[ \t]+"));
    let re_newlines = RE_NEWLINES.get_or_init(|| static_regex(r"\n{3,}"));

    // 1. Drop script / style blocks (content included).
    let s = re_script.replace_all(html, " ");
    let s = re_style.replace_all(&s, " ");

    // 2. Block-level tags -> newline so paragraphs break visually.
    let s = re_block.replace_all(&s, "\n");

    // 3. Strip all remaining tags.
    let s = re_tag.replace_all(&s, "");

    // 4. Decode common HTML entities.
    let s = s
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&hellip;", "…")
        .replace("&laquo;", "«")
        .replace("&raquo;", "»");

    // 5. Collapse runs of whitespace; preserve paragraph breaks (2+ newlines -> blank line).
    let s = re_spaces.replace_all(&s, " ");
    let s = re_newlines.replace_all(&s, "\n\n");

    s.trim().to_string()
}

/// Return `true` if the address is private, loopback, link-local, shared
/// (carrier-grade NAT) or unspecified.
fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local() // includes the 169.254.169.254 IMDS endpoint
                || (o[0] == 100 && (64..=127).contains(&o[1])) // 100.64.0.0/10
                || o[0] == 0 // 0.0.0.0/8 "this host"
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || (segs[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local
                || (segs[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| is_private_ip(IpAddr::V4(v4)))
        }
    }
}

/// Strip the surrounding `[...]` from an IPv6 host literal as serialized by the
/// `url` crate. Returns the input unchanged when the brackets are absent or
/// unbalanced.
fn host_without_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

/// Return `true` if the URL's host is localhost, a loopback address, or a
/// private/link-local IP range -- any destination that should not be reachable
/// from an SSRF attack.
pub(crate) fn is_private_host(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return true;
    };
    let Some(host) = parsed.host_str() else {
        return true;
    };
    let host_lc = host_without_brackets(host).to_ascii_lowercase();

    if host_lc == "localhost" || host_lc.ends_with(".localhost") {
        return true;
    }
    // .local mDNS names resolve to the LAN.
    if host_lc.ends_with(".local") {
        return true;
    }
    host_lc.parse::<IpAddr>().is_ok_and(is_private_ip)
}

/// Resolve the URL's host and return `(host, addresses)`, or `None` (blocked)
/// if resolution fails or *any* address is private.
///
/// The request must be pinned to the returned addresses: resolving again at
/// connect time would let a rebinding DNS server answer differently.
pub(crate) fn resolve_public(url: &str) -> Option<(String, Vec<SocketAddr>)> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = host_without_brackets(parsed.host_str()?).to_string();
    let port = parsed.port_or_known_default()?;
    let addrs: Vec<SocketAddr> = (host.as_str(), port).to_socket_addrs().ok()?.collect();
    if addrs.is_empty() || addrs.iter().any(|a| is_private_ip(a.ip())) {
        return None;
    }
    Some((host, addrs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decode_handles_basic_encoding() {
        assert_eq!(percent_decode("hello+world"), "hello world");
        assert_eq!(percent_decode("foo%2Fbar"), "foo/bar");
        assert_eq!(percent_decode("a%20b"), "a b");
    }

    #[test]
    fn percent_decode_handles_utf8_sequences() {
        // "é" encodes as %C3%A9 in UTF-8
        assert_eq!(percent_decode("%C3%A9"), "é");
    }

    #[test]
    fn strip_html_removes_tags_and_decodes_entities() {
        let html = "<p>Hello &amp; <b>world</b>!&nbsp;It&#39;s fine.</p>";
        let out = strip_html(html);
        assert!(out.contains("Hello & world!"), "{out}");
        assert!(out.contains("It's fine."), "{out}");
        assert!(!out.contains('<'), "{out}");
    }

    #[test]
    fn strip_html_drops_script_and_style_content() {
        let html = "<style>body{color:red}</style><script>alert(1)</script><p>visible</p>";
        let out = strip_html(html);
        assert!(out.contains("visible"), "{out}");
        assert!(!out.contains("color:red"), "{out}");
        assert!(!out.contains("alert"), "{out}");
    }

    #[test]
    fn is_private_host_localhost() {
        assert!(is_private_host("http://localhost/path"));
        assert!(is_private_host("https://localhost:8080/x"));
    }

    #[test]
    fn is_private_host_loopback_ipv4() {
        assert!(is_private_host("http://127.0.0.1/"));
        assert!(is_private_host("http://127.1.2.3/"));
    }

    #[test]
    fn is_private_host_private_ipv4_ranges() {
        assert!(is_private_host("http://10.0.0.1/"));
        assert!(is_private_host("http://10.255.255.255/"));
        assert!(is_private_host("http://172.16.0.1/"));
        assert!(is_private_host("http://172.31.255.255/"));
        assert!(is_private_host("http://192.168.1.100/"));
    }

    #[test]
    fn is_private_host_link_local_imds() {
        // 169.254.169.254 is the AWS/GCP IMDS endpoint -- must be blocked.
        assert!(is_private_host("http://169.254.169.254/latest/meta-data/"));
    }

    #[test]
    fn is_private_host_ipv6_loopback() {
        assert!(is_private_host("http://[::1]/"));
        assert!(is_private_host("http://[::1]:9000/"));
    }

    #[test]
    fn is_private_host_ipv6_unique_local() {
        // fc00::/7 -- unique local addresses (fd00:: is in range, fc00:: is too)
        assert!(is_private_host("http://[fd12:3456:789a::1]/"));
        assert!(is_private_host("http://[fc00::1]/path"));
    }

    #[test]
    fn is_private_host_ipv6_link_local() {
        // fe80::/10 -- link-local addresses
        assert!(is_private_host("http://[fe80::1]/"));
        assert!(is_private_host("http://[fe80::dead:beef]:8080/api"));
    }

    #[test]
    fn is_private_host_ipv6_public_returns_false() {
        // 2001:db8::/32 is documentation range (publicly routable prefix)
        assert!(!is_private_host("https://[2001:db8::1]/"));
        assert!(!is_private_host("https://[2606:4700:4700::1111]/dns")); // Cloudflare
    }

    #[test]
    fn is_private_host_mdns_local() {
        assert!(is_private_host("http://mydevice.local/api"));
    }

    #[test]
    fn is_private_host_public_address_returns_false() {
        assert!(!is_private_host("https://example.com/"));
        assert!(!is_private_host("https://8.8.8.8/dns"));
        assert!(!is_private_host("https://172.32.0.1/")); // just outside 172.16-31
    }

    #[test]
    fn is_private_host_strips_port_correctly() {
        assert!(is_private_host("http://192.168.0.1:3000/api"));
        assert!(!is_private_host("http://93.184.216.34:443/"));
    }

    #[test]
    fn is_private_host_handles_userinfo_with_private_host() {
        assert!(is_private_host("http://user:pass@192.168.0.1/admin"));
        assert!(is_private_host("http://example.com@127.0.0.1/"));
    }

    #[test]
    fn is_private_host_invalid_url_fails_closed() {
        assert!(is_private_host("not a url"));
        assert!(is_private_host("http://"));
    }

    #[test]
    fn is_private_host_ipv4_mapped_ipv6_loopback() {
        assert!(is_private_host("http://[::ffff:127.0.0.1]/"));
        assert!(is_private_host("http://[::ffff:127.0.0.1]:8080/"));
    }

    #[test]
    fn is_private_host_ipv4_mapped_ipv6_private() {
        assert!(is_private_host("http://[::ffff:10.0.0.1]/"));
        assert!(is_private_host("http://[::ffff:192.168.1.1]/"));
        assert!(is_private_host("http://[::ffff:169.254.169.254]/"));
    }

    #[test]
    fn is_private_host_ipv4_mapped_ipv6_public_returns_false() {
        assert!(!is_private_host("http://[::ffff:93.184.216.34]/"));
    }

    #[test]
    fn is_private_host_ipv6_unspecified() {
        assert!(is_private_host("http://[::]/"));
        assert!(is_private_host("http://[::]:8080/"));
    }

    #[test]
    fn resolve_public_blocks_localhost() {
        // "localhost" should resolve to 127.0.0.1 or ::1 on all platforms.
        assert!(resolve_public("http://localhost/").is_none());
        assert!(resolve_public("http://localhost:8080/path").is_none());
    }

    #[test]
    fn resolve_public_invalid_url_fails_closed() {
        assert!(resolve_public("not a url").is_none());
        assert!(resolve_public("http://").is_none());
    }

    #[test]
    fn resolve_public_bracketed_ipv6_loopback_blocked() {
        // host_str returns "[::1]"; without bracket stripping ToSocketAddrs
        // would fail to parse and we'd block via fail-closed for the wrong
        // reason. With stripping, the literal parses as ::1 directly.
        assert!(resolve_public("http://[::1]/").is_none());
        assert!(resolve_public("http://[::1]:8080/").is_none());
    }

    #[test]
    fn resolve_public_bracketed_public_ipv6_allowed() {
        // Public IPv6 literal must pass after bracket stripping — no DNS
        // needed since ToSocketAddrs parses the address directly.
        assert!(resolve_public("https://[2606:4700:4700::1111]/dns").is_some());
    }

    #[test]
    fn host_without_brackets_strips_balanced_brackets_only() {
        assert_eq!(host_without_brackets("[::1]"), "::1");
        assert_eq!(host_without_brackets("example.com"), "example.com");
        assert_eq!(host_without_brackets("[unclosed"), "[unclosed");
        assert_eq!(host_without_brackets("unopened]"), "unopened]");
    }

    #[test]
    fn is_private_host_shared_and_this_host_ranges() {
        assert!(is_private_host("http://100.64.0.1/"));
        assert!(is_private_host("http://100.127.255.255/"));
        assert!(!is_private_host("http://100.128.0.1/"));
        assert!(is_private_host("http://0.1.2.3/"));
        assert!(is_private_host("http://foo.localhost/"));
    }

    #[test]
    fn pinned_client_connects_only_to_given_address() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = s.read(&mut [0u8; 1024]);
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\npinned")
                .unwrap();
        });
        // `.invalid` never resolves, so success proves DNS was not consulted.
        let client = pinned_client("pin.invalid", &[addr]).unwrap();
        let url = format!("http://pin.invalid:{}/", addr.port());
        let body = client.get(url).send().unwrap().text().unwrap();
        assert_eq!(body, "pinned");
        server.join().unwrap();
    }
}

use std::{
    io,
    net::{IpAddr, SocketAddr},
    time::Duration,
};

/// Only DNS names. No URL syntax, wildcard, alternate port, local name, or IP literal.
pub fn valid_host(host: &str) -> bool {
    host.len() <= 253
        && host.contains('.')
        && !host.ends_with('.')
        && host.parse::<IpAddr>().is_err()
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && ![
            ".localhost",
            ".local",
            ".internal",
            ".test",
            ".invalid",
            ".example",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix))
}

pub fn public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(a == 0
                || a == 10
                || a == 127
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && (b == 168 || b == 0 || (b == 88 && c == 99)))
                || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
                || (a == 203 && b == 0 && c == 113))
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            // Native global unicast (`2000::/3`) only. Refuse mapped IPv4, NAT64, 6to4 (`2002::/16`),
            // IANA special-purpose protocol assignments (`2001:0000::/23`, including Teredo
            // `2001:0000::/32`, benchmarking `2001:0002::/48`, and ORCHID `2001:0010::/28` /
            // `2001:0020::/28`), documentation (`2001:0db8::/32` and `3fff::/20`), and AS112
            // (`2620:004f:8000::/48`), while allowing RIR global unicast in `2001:0200::/23+`
            // (such as Google `2001:4860::/32`).
            let is_iana_2001_special =
                segments[0] == 0x2001 && (segments[1] < 0x0200 || segments[1] == 0x0db8);
            let is_as112 = segments[0] == 0x2620 && segments[1] == 0x004f && segments[2] == 0x8000;
            (segments[0] & 0xe000) == 0x2000
                && !is_iana_2001_special
                && segments[0] != 0x2002
                && !is_as112
                && !(segments[0] == 0x3fff && segments[1] & 0xf000 == 0)
        }
    }
}

pub(crate) async fn resolve_port(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    if port == 0 || !valid_host(host) {
        return Err(io::Error::other("invalid upstream hostname or port"));
    }
    let addresses: Vec<_> = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| io::Error::other("DNS timeout"))??
    .collect();
    if addresses.is_empty()
        || addresses
            .iter()
            .any(|address| !public_address(address.ip()))
    {
        return Err(io::Error::other("DNS returned a non-public address"));
    }
    Ok(addresses)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn literal_private_metadata_and_reserved_addresses_are_refused() {
        for ip in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.1.1",
            "192.168.1.1",
            "192.0.2.1",
            "198.18.1.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::ffff:127.0.0.1",
            "64:ff9b::127.0.0.1",
            "fe80::1",
            "fc00::1",
            "2001::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "2001:2::1",
            "2001:10::1",
            "2001:20::1",
            "2001:db8::1",
            "2002:7f00:1::",
            "2620:4f:8000::1",
            "3fff::1",
        ] {
            assert!(!public_address(ip.parse().unwrap()), "{ip}");
            assert!(!valid_host(ip), "{ip}");
        }
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "172.217.113.4",
            "2001:4860:4860::8888",
            "2001:4860:4843:400::",
            "2606:4700:4700::1111",
        ] {
            assert!(public_address(ip.parse().unwrap()), "{ip}");
        }
        for host in [
            "localhost",
            "api.example.test",
            "api.openai.com:443",
            "user@api.openai.com",
            "*.openai.com",
            "api.openai.com.",
            "API.OPENAI.COM",
            "api..openai.com",
            "-api.openai.com",
        ] {
            assert!(!valid_host(host), "{host}");
        }
        assert!(valid_host("api.openai.com"));
    }
}

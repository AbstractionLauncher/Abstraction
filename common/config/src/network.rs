use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use http::uri::Authority;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    pub host: IpAddr,
    pub port: u16,
    pub public_url: Option<String>,
    pub mirror_url: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_anonymous: bool,
}

impl Default for Network {
    fn default() -> Self {
        Self {
            host: Ipv4Addr::LOCALHOST.into(),
            port: 18472,
            public_url: None,
            mirror_url: None,
            allow_anonymous: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    pub http: String,
    pub ws: String,
}

impl Network {
    pub(super) fn validate(&mut self) -> Result<(), &'static str> {
        if self.port == 0 {
            return Err("network.port must be between 1 and 65535");
        }
        if let Some(url) = &mut self.public_url {
            *url = normalize_origin(url).ok_or(
                "network.public_url must be an HTTP(S) origin like https://launcher.example.com",
            )?;
        }
        if let Some(url) = &mut self.mirror_url {
            *url = normalize_origin(url).ok_or(
                "network.mirror_url must be an HTTP(S) origin like https://mirror.example.com",
            )?;
        }
        Ok(())
    }

    pub fn endpoints(&self) -> Endpoints {
        let http = self.public_url.clone().unwrap_or_else(|| {
            let host = match self.host {
                IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
                IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
                ip => ip,
            };
            format!("http://{}", SocketAddr::new(host, self.port))
        });
        let ws = format!("{}/ws", http.replacen("http", "ws", 1));
        Endpoints { http, ws }
    }
}

pub fn normalize_origin(url: &str) -> Option<String> {
    let url = url.to_ascii_lowercase();
    let (scheme, address) = url.split_once("://")?;
    if !matches!(scheme, "http" | "https") || address.contains('@') {
        return None;
    }
    let authority: Authority = address.strip_suffix('/').unwrap_or(address).parse().ok()?;
    let host = authority.host();
    let name = if let Some(literal) = host.strip_prefix('[') {
        let ip: Ipv6Addr = literal.strip_suffix(']')?.parse().ok()?;
        if IpAddr::V6(ip).to_canonical().is_unspecified() {
            return None;
        }
        format!("[{ip}]")
    } else if let Ok(ip) = host.parse::<Ipv4Addr>() {
        if ip.is_unspecified() {
            return None;
        }
        ip.to_string()
    } else if valid_hostname(host) {
        host.to_owned()
    } else {
        return None;
    };

    let suffix = authority.as_str().strip_prefix(host)?;
    if suffix.is_empty() {
        return Some(format!("{scheme}://{name}"));
    }
    let port = authority.port_u16()?;
    if port == 0
        || !suffix
            .strip_prefix(':')?
            .bytes()
            .all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(format!("{scheme}://{name}:{port}"))
}

pub(super) fn valid_hostname(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or_default();
    if last.bytes().all(|c| c.is_ascii_digit())
        || last
            .strip_prefix("0x")
            .is_some_and(|s| s.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return false;
    }
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_does_not_override_server_endpoints() {
        let mut network = Network {
            mirror_url: Some("HTTP://[2001:db8::1]:8080/".into()),
            ..Network::default()
        };
        network.validate().unwrap();
        assert_eq!(
            network.mirror_url.as_deref(),
            Some("http://[2001:db8::1]:8080")
        );
        assert_eq!(network.endpoints(), Network::default().endpoints());
        for invalid in [
            "wss://mirror.test",
            "https://mirror.test?file",
            "http://0.0.0.0",
        ] {
            network.mirror_url = Some(invalid.into());
            assert!(
                network
                    .validate()
                    .unwrap_err()
                    .contains("network.mirror_url")
            );
        }
    }

    #[test]
    fn local_endpoints_never_advertise_wildcard_listeners() {
        for (host, advertised) in [
            ("0.0.0.0", "127.0.0.1"),
            ("::", "[::1]"),
            ("2001:db8::1", "[2001:db8::1]"),
        ] {
            let config = Network {
                host: host.parse().unwrap(),
                ..Network::default()
            };
            let endpoints = config.endpoints();
            assert_eq!(endpoints.http, format!("http://{advertised}:18472"));
            assert_eq!(endpoints.ws, format!("ws://{advertised}:18472/ws"));
        }
    }

    #[test]
    fn accepts_dns_and_ip_origins() {
        assert_eq!(
            normalize_origin("HTTPS://Play.Example.com:0443/").as_deref(),
            Some("https://play.example.com:443")
        );
        for origin in [
            "http://localhost:3000",
            "https://xn--e1afmkfd.xn--p1ai",
            "http://192.0.2.1",
            "https://[2001:db8::1]:65535",
        ] {
            assert_eq!(normalize_origin(origin).as_deref(), Some(origin));
        }
    }

    #[test]
    fn rejects_non_origins_and_invalid_hosts_or_ports() {
        for url in [
            "",
            "launcher.example.com",
            "wss://host",
            "https://",
            "https://host//",
            "https://host/../",
            "https://host?",
            "https://host/#",
            "http://user:pass@host",
            "https://  host",
            "https://host ",
            "http://*.example.com",
            "http://bad_name",
            "http://-host",
            "http://host-",
            "http://a..b",
            "http://0.0.0.0",
            "http://[::]",
            "http://256.2.3.4",
            "http://0x00",
            "http://[foo]",
            "http://[::1]other",
            "http://host:",
            "http://host:+12",
            "http://host:0",
            "http://[::1]:65536",
        ] {
            assert_eq!(normalize_origin(url), None, "{url}");
        }
    }
}

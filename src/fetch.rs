// Copyright AI-Catalog Contributors (https://github.com/Agent-Card/ai-catalog-explorer)
// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! An HTTP fetcher that is safe to run for strangers: it refuses private addresses and
//! records every request so the page can show the trace.
//!
//! Two switches loosen it for local development, and both are off by default:
//! `EXPLORER_ALLOW_PRIVATE=true` allows private and loopback addresses and any port,
//! and `EXPLORER_ALLOW_HTTP=true` allows `http`. Redirects follow the same rules.

use std::cell::{Cell, RefCell};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use ai_catalog_discover::{
    Attempt, Discovery, Error, Fetcher, HttpFetcher, Method, Response, WELL_KNOWN_PATH,
};
use ipnet::IpNet;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;
use serde::Serialize;
use url::{Host, Url};

const BLOCKED: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    "224.0.0.0/3",
    "::/128",
    "::1/128",
    "64:ff9b::/96",
    "2001:db8::/32",
    "fc00::/7",
    "fe80::/10",
    "ff00::/8",
];

static BLOCKED_NETS: LazyLock<Vec<IpNet>> =
    LazyLock::new(|| BLOCKED.iter().map(|net| net.parse().unwrap()).collect());

/// Whether `ip` is a public address that may be requested.
pub fn is_public(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    };
    !BLOCKED_NETS.iter().any(|net| net.contains(&ip))
}

/// The development switches. Both are off unless the variable is `true`.
#[derive(Clone, Copy, Default)]
pub struct Allow {
    /// `EXPLORER_ALLOW_PRIVATE`: private and loopback addresses, and any port.
    pub private: bool,
    /// `EXPLORER_ALLOW_HTTP`: plain `http`.
    pub http: bool,
}

/// Read once, so every request in this process follows the same rules.
pub static ALLOW: LazyLock<Allow> = LazyLock::new(|| Allow {
    private: switch("EXPLORER_ALLOW_PRIVATE"),
    http: switch("EXPLORER_ALLOW_HTTP"),
});

fn switch(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value.trim().eq_ignore_ascii_case("true"))
}

/// Only `https` on the default port, and no private IP literal. Host names are checked
/// when they resolve, see [`PublicOnly`]. [`Allow`] lifts these limits.
fn check_url(url: &Url, allow: Allow) -> Result<(), String> {
    match url.scheme() {
        "https" => {}
        "http" if allow.http => {}
        _ => return Err("only https is allowed".into()),
    }
    if url.port().is_some() && !allow.private {
        return Err("only the default https port is allowed".into());
    }
    let ip = match url.host() {
        Some(Host::Ipv4(ip)) => Some(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => Some(IpAddr::V6(ip)),
        Some(Host::Domain(_)) => None,
        None => return Err("the URL has no host".into()),
    };
    match ip {
        Some(ip) if !allow.private && !is_public(ip) => Err("that address is not public".into()),
        _ => Ok(()),
    }
}

/// Resolves names and drops private addresses, so the check applies to the address that
/// is connected to and a rebinding DNS record gets nowhere.
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|addr| is_public(addr.ip()))
                .collect();
            if addrs.is_empty() {
                return Err("the host resolves to no public address".into());
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// The discovery fetcher with the guards on, as far as [`ALLOW`] keeps them.
pub struct Guarded(HttpFetcher);

impl Guarded {
    pub fn new() -> Result<Self, reqwest::Error> {
        let allow = *ALLOW;
        if allow.private {
            eprintln!("warning: EXPLORER_ALLOW_PRIVATE is on: private addresses and any port");
        }
        if allow.http {
            eprintln!("warning: EXPLORER_ALLOW_HTTP is on: plain http is requested");
        }
        let mut builder = reqwest::blocking::Client::builder()
            .user_agent("ai-catalog-explorer")
            .timeout(Duration::from_secs(10))
            .redirect(Policy::custom(move |attempt| {
                if attempt.previous().len() >= 5 {
                    attempt.error("too many redirects")
                } else if let Err(reason) = check_url(attempt.url(), allow) {
                    attempt.error(reason)
                } else {
                    attempt.follow()
                }
            }));
        if !allow.private {
            builder = builder.dns_resolver(Arc::new(PublicOnly));
        }
        Ok(Self(HttpFetcher::with_client(builder.build()?)))
    }
}

impl Fetcher for Guarded {
    fn get(&self, url: &Url) -> Result<Response, String> {
        check_url(url, *ALLOW)?;
        self.0.get(url)
    }
}

/// Discovery of an `http://` address, which `discover_with` does not request. Used only
/// with `EXPLORER_ALLOW_HTTP`: the address itself, then its well-known URI.
pub fn discover_http(fetcher: &dyn Fetcher, input: &str) -> Result<Discovery, Error> {
    let input = input.trim();
    let start = Url::parse(input).map_err(|error| Error::InvalidInput {
        input: input.to_string(),
        reason: error.to_string(),
    })?;
    let mut attempts = Vec::new();
    let mut candidates = vec![(start.clone(), Method::Direct)];
    if let Ok(url) = start.join(WELL_KNOWN_PATH)
        && url != start
    {
        candidates.push((url, Method::WellKnown));
    }
    for (url, method) in candidates {
        match fetch_catalog(fetcher, &url, method) {
            Ok(found) => return Ok(found),
            Err(reason) => attempts.push(Attempt {
                url: url.to_string(),
                method,
                reason,
            }),
        }
    }
    Err(Error::NotFound {
        input: input.to_string(),
        attempts,
    })
}

fn fetch_catalog(fetcher: &dyn Fetcher, url: &Url, method: Method) -> Result<Discovery, String> {
    let response = fetcher.get(url)?;
    if !response.is_success() {
        return Err(format!("HTTP {}", response.status));
    }
    match ai_catalog::parse_slice(&response.body) {
        Ok(catalog) => Ok(Discovery {
            url: response.url.to_string(),
            method,
            catalog,
            bytes: response.body,
        }),
        Err(error) => Err(format!("not an AI Catalog document: {error}")),
    }
}

/// What verification may fetch: DID documents and artifacts, a few per catalog.
///
/// Each URL is requested once per catalog: every signature by one signer names
/// the same DID document, so a catalog whose entries its publisher endorses
/// would otherwise spend its budget on that one document.
pub struct Evidence<'a> {
    inner: &'a dyn Fetcher,
    left: Cell<usize>,
    fetched: RefCell<Vec<(String, Answer)>>,
}

/// What one request gave: the body, or why there is none.
type Answer = Result<Vec<u8>, String>;

impl<'a> Evidence<'a> {
    pub fn new(inner: &'a dyn Fetcher, budget: usize) -> Self {
        Self {
            inner,
            left: Cell::new(budget),
            fetched: RefCell::new(Vec::new()),
        }
    }

    fn request(&self, url: &str) -> Answer {
        let left = self.left.get();
        if left == 0 {
            return Err("too many requests for one catalog".into());
        }
        self.left.set(left - 1);
        let url = Url::parse(url).map_err(|e| e.to_string())?;
        let response = self.inner.get(&url)?;
        if response.is_success() {
            Ok(response.body)
        } else {
            Err(format!("HTTP {}", response.status))
        }
    }
}

impl ai_catalog_validate::Fetch for Evidence<'_> {
    fn get(&self, url: &str) -> Result<Vec<u8>, String> {
        if let Some((_, answer)) = self.fetched.borrow().iter().find(|(u, _)| u == url) {
            return answer.clone();
        }
        let answer = self.request(url);
        self.fetched
            .borrow_mut()
            .push((url.to_string(), answer.clone()));
        answer
    }
}

/// One request of the discovery, as the page shows it.
#[derive(Debug, Serialize)]
pub struct Hop {
    pub url: String,
    /// Where the response came from, when a redirect changed it.
    pub final_url: Option<String>,
    pub status: Option<u16>,
    pub content_type: Option<String>,
    pub link_headers: Vec<String>,
    pub error: Option<String>,
    /// What discovery made of the response.
    pub note: Option<String>,
}

/// Records the requests made through `inner`.
pub struct Tracing<'a> {
    inner: &'a dyn Fetcher,
    hops: RefCell<Vec<Hop>>,
}

impl<'a> Tracing<'a> {
    pub fn new(inner: &'a dyn Fetcher) -> Self {
        Self {
            inner,
            hops: RefCell::default(),
        }
    }

    pub fn into_hops(self) -> Vec<Hop> {
        self.hops.into_inner()
    }
}

impl Fetcher for Tracing<'_> {
    fn get(&self, url: &Url) -> Result<Response, String> {
        let result = self.inner.get(url);
        let hop = match &result {
            Ok(response) => Hop {
                url: url.to_string(),
                final_url: (response.url != *url).then(|| response.url.to_string()),
                status: Some(response.status),
                content_type: response.content_type.clone(),
                link_headers: response.link_headers.clone(),
                error: None,
                note: None,
            },
            Err(error) => Hop {
                url: url.to_string(),
                final_url: None,
                status: None,
                content_type: None,
                link_headers: Vec::new(),
                error: Some(error.clone()),
                note: None,
            },
        };
        self.hops.borrow_mut().push(hop);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_catalog_validate::Fetch as _;

    /// Serves an empty body for any URL and counts the requests.
    struct Counting(Cell<usize>);

    impl Fetcher for Counting {
        fn get(&self, url: &Url) -> Result<Response, String> {
            self.0.set(self.0.get() + 1);
            Ok(Response {
                url: url.clone(),
                status: 200,
                content_type: None,
                link_headers: Vec::new(),
                body: b"{}".to_vec(),
            })
        }
    }

    #[test]
    fn evidence_requests_a_url_once_per_catalog() {
        let inner = Counting(Cell::new(0));
        let evidence = Evidence::new(&inner, 2);
        let did = "https://acme.example/.well-known/did.json";
        for _ in 0..8 {
            assert!(
                evidence.get(did).is_ok(),
                "the same DID document, from memory"
            );
        }
        assert!(evidence.get("https://acme.example/a.json").is_ok());
        assert_eq!(inner.0.get(), 2);
        assert_eq!(
            evidence.get("https://acme.example/b.json"),
            Err("too many requests for one catalog".to_string())
        );
    }

    #[test]
    fn private_addresses_are_refused() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["93.184.216.34", "2606:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn only_plain_https_to_public_hosts_is_requested() {
        for url in [
            "http://example.com/",
            "https://example.com:8443/",
            "https://127.0.0.1/",
            "https://[::1]/",
            "https://169.254.169.254/latest",
        ] {
            assert!(
                check_url(&Url::parse(url).unwrap(), Allow::default()).is_err(),
                "{url}"
            );
        }
        assert!(
            check_url(
                &Url::parse("https://example.com/x").unwrap(),
                Allow::default()
            )
            .is_ok()
        );
    }

    #[test]
    fn the_switches_allow_local_addresses_and_http() {
        let local = Url::parse("https://localhost:18443/").unwrap();
        let plain = Url::parse("http://127.0.0.1:18889/").unwrap();
        let private = Allow {
            private: true,
            http: false,
        };
        assert!(check_url(&local, private).is_ok());
        assert!(check_url(&plain, private).is_err());
        let both = Allow {
            private: true,
            http: true,
        };
        assert!(check_url(&plain, both).is_ok());
        assert!(check_url(&Url::parse("ftp://localhost/").unwrap(), both).is_err());
        let http_only = Allow {
            private: false,
            http: true,
        };
        assert!(check_url(&Url::parse("http://example.com/").unwrap(), http_only).is_ok());
        assert!(check_url(&plain, http_only).is_err());
    }
}

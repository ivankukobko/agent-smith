//! Requests that a model or a remote server chooses the address of: `web_fetch`, and signing in to an MCP server
//! on the internet. They must not be turned on the user's own network (a router, a cloud metadata service, a
//! service on localhost), so an [`Egress`] decides where they may go:
//!
//! - A host *name* is connected to only at its public addresses (see [`is_public`]); `localhost` reaches loopback
//!   when the caller allows it.
//! - Proxies come only from `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY` / `NO_PROXY`, read the way reqwest reads
//!   them, and never from the system settings (macOS, Windows), so smith knows which requests a proxy carries.
//!   A proxy resolves names itself, so for those requests [`Egress::check`] resolves the name here first and
//!   refuses it if *any* address is private. A name that doesn't resolve here is left to the proxy.
//! - Through a proxy on another machine, `localhost` would be that machine, so it's refused.
//! - The proxy's own name may resolve to a private address (it's usually on the user's network), but only the
//!   connection to the proxy gets that: a URL naming the proxy host is refused.
//!
//! - [`Egress::for_user_host`] lifts this for one host, which the user named in their own config.
//!
//! [`Egress::check`] runs before every request, every redirect hop included: callers follow redirects themselves.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::future::BoxFuture;
use hyper_util::client::proxy::matcher::Matcher;
use url::{Host, Url};

/// Resolves a host name and port to addresses. Tests swap it for a fixed table.
type Lookup =
    Arc<dyn Fn(String, u16) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> + Send + Sync>;

/// Where requests a model or a remote server points may go. Cheap to clone.
#[derive(Clone)]
pub struct Egress {
    inner: Arc<Inner>,
}

struct Inner {
    proxies: Matcher,
    /// Lowercase host names (no trailing dot) of the proxies: only connections to the proxy may resolve them to a
    /// private address.
    proxy_hosts: Vec<String>,
    /// `localhost` and loopback addresses may be reached (directly, or through a proxy on this machine).
    loopback: bool,
    /// A host the user named in their own config, which may be on their network. Normalized.
    user_host: Option<String>,
    lookup: Lookup,
}

impl Inner {
    fn is_user_host(&self, host: &str) -> bool {
        self.user_host.as_deref() == Some(normalize(host).as_str())
    }
}

impl std::fmt::Debug for Egress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Egress")
            .field("proxy_hosts", &self.inner.proxy_hosts)
            .field("loopback", &self.inner.loopback)
            .finish_non_exhaustive()
    }
}

impl Egress {
    /// With the proxies set in the environment. `loopback`: whether `localhost` may be reached.
    pub fn from_env(loopback: bool) -> Self {
        let names = [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ];
        let values: Vec<String> = names.iter().filter_map(|n| std::env::var(n).ok()).collect();
        Self::new(Matcher::from_env(), &values, loopback, system_lookup())
    }

    /// [`Self::from_env`], but `host` may also be on the user's own network. Only for a host from the user's own
    /// config: never one a model, a project or a server chose.
    pub fn for_user_host(host: &str) -> Self {
        Self::from_env(true).reaching(host)
    }

    fn reaching(mut self, host: &str) -> Self {
        // Just made, so not shared yet; if it were, the host would stay unreachable.
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.user_host = Some(normalize(host));
        }
        self
    }

    /// No proxy, and names resolve only through `hosts`: for tests, where real names can't be pointed anywhere.
    pub fn with_hosts(loopback: bool, hosts: &[(&str, &[IpAddr])]) -> Self {
        let hosts: Vec<(String, Vec<IpAddr>)> = hosts
            .iter()
            .map(|(name, ips)| (normalize(name), ips.to_vec()))
            .collect();
        let lookup: Lookup = Arc::new(move |host, port| {
            let found = hosts
                .iter()
                .find(|(name, _)| *name == normalize(&host))
                .map(|(_, ips)| ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect());
            Box::pin(async move {
                found.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown name"))
            })
        });
        Self::new(Matcher::builder().build(), &[], loopback, lookup)
    }

    /// The addresses of `host`, as this egress resolves names.
    pub async fn lookup(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        (self.inner.lookup)(host.to_owned(), port).await
    }

    fn new(proxies: Matcher, proxy_values: &[String], loopback: bool, lookup: Lookup) -> Self {
        let mut proxy_hosts: Vec<String> = proxy_values
            .iter()
            .filter_map(|v| {
                let v = v.trim();
                let url = Url::parse(v)
                    .or_else(|_| Url::parse(&format!("http://{v}")))
                    .ok()?;
                match url.host()? {
                    Host::Domain(d) => Some(normalize(d)),
                    Host::Ipv4(_) | Host::Ipv6(_) => None,
                }
            })
            .filter(|h| !h.is_empty())
            .collect();
        proxy_hosts.sort();
        proxy_hosts.dedup();
        Self {
            inner: Arc::new(Inner {
                proxies,
                proxy_hosts,
                loopback,
                user_host: None,
                lookup,
            }),
        }
    }

    /// A client builder that goes through these proxies only and connects to host names at allowed addresses
    /// only. Callers must not let it follow redirects: they follow them themselves, after [`Egress::check`].
    pub fn client_builder(&self) -> reqwest::ClientBuilder {
        let routes = self.clone();
        reqwest::Client::builder()
            // Drops the proxies reqwest would take from the environment and the system settings.
            .no_proxy()
            .proxy(reqwest::Proxy::custom(move |url: &Url| {
                routes.proxy_for(url)
            }))
            .dns_resolver(Arc::new(Resolver(self.inner.clone())))
            .redirect(reqwest::redirect::Policy::none())
    }

    /// The proxy a request to `url` goes through, with its credentials; `None` when it goes directly.
    pub fn proxy_for(&self, url: &Url) -> Option<Url> {
        let uri: http::Uri = url.as_str().parse().ok()?;
        let intercept = self.inner.proxies.intercept(&uri)?;
        let mut proxy = Url::parse(&intercept.uri().to_string()).ok()?;
        let credentials = intercept
            .raw_auth()
            .map(|(u, p)| (u.to_owned(), p.to_owned()))
            .or_else(|| basic_credentials(intercept.basic_auth()?.to_str().ok()?));
        if let Some((user, password)) = credentials {
            proxy.set_username(&user).ok()?;
            proxy.set_password(Some(&password)).ok()?;
        }
        Some(proxy)
    }

    /// Whether a request to `url` may be sent; the error says why not. Run it before every request and every
    /// redirect hop: through a proxy, nothing else checks where a name leads.
    pub async fn check(&self, url: &Url) -> Result<(), String> {
        let inner = &self.inner;
        let host = url.host().ok_or_else(|| format!("{url} has no host"))?;
        let loopback_target = match &host {
            Host::Domain(d) => normalize(d) == "localhost",
            Host::Ipv4(ip) => ip.is_loopback(),
            Host::Ipv6(ip) => ip.is_loopback(),
        };
        if let Host::Domain(d) = &host
            && inner.proxy_hosts.contains(&normalize(d))
        {
            return Err(format!(
                "{d} is the proxy set in the environment, which isn't reached directly"
            ));
        }
        if loopback_target && !inner.loopback {
            return Err(format!(
                "{host} is this machine, which isn't reached from here"
            ));
        }
        let literal = match &host {
            Host::Ipv4(ip) => Some(IpAddr::V4(*ip)),
            Host::Ipv6(ip) => Some(IpAddr::V6(*ip)),
            Host::Domain(_) => None,
        };
        if let Some(ip) = literal
            && !loopback_target
            && !is_public(ip)
            && !inner.is_user_host(&ip.to_string())
        {
            return Err(format!("{ip} is a private or local address"));
        }
        let Some(proxy) = self.proxy_for(url) else {
            return Ok(()); // The resolver checks names on the way.
        };
        if loopback_target {
            let proxy_local = match proxy.host() {
                Some(Host::Domain(d)) => normalize(d) == "localhost",
                Some(Host::Ipv4(ip)) => ip.is_loopback(),
                Some(Host::Ipv6(ip)) => ip.is_loopback(),
                None => false,
            };
            return if proxy_local {
                Ok(())
            } else {
                Err(format!(
                    "{host} would go through the proxy {}, where it means the proxy's own machine",
                    proxy.host_str().unwrap_or_default()
                ))
            };
        }
        let Host::Domain(name) = host else {
            return Ok(());
        };
        if inner.is_user_host(name) {
            return Ok(());
        }
        let port = url.port_or_known_default().unwrap_or(443);
        let Ok(addrs) = (inner.lookup)(name.to_owned(), port).await else {
            return Ok(()); // The proxy may know names this machine doesn't.
        };
        match addrs.iter().find(|a| !is_public(a.ip())) {
            Some(private) => Err(format!(
                "{name} points to a private or local address ({}), which isn't reached by name",
                private.ip()
            )),
            None => Ok(()),
        }
    }
}

/// The user and password in a `Basic` authorization value.
fn basic_credentials(header: &str) -> Option<(String, String)> {
    let encoded = header.strip_prefix("Basic ")?;
    let decoded = String::from_utf8(STANDARD.decode(encoded.trim()).ok()?).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

fn normalize(host: &str) -> String {
    host.trim_end_matches('.').to_ascii_lowercase()
}

fn system_lookup() -> Lookup {
    Arc::new(|host, port| {
        Box::pin(async move {
            Ok(tokio::net::lookup_host((host.as_str(), port))
                .await?
                .collect())
        })
    })
}

/// Resolves host names to the addresses an [`Egress`] allows. IP literals in a URL don't come through here.
struct Resolver(Arc<Inner>);

impl reqwest::dns::Resolve for Resolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let inner = self.0.clone();
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let addrs = (inner.lookup)(host.clone(), 0).await?;
            let allowed = allowed_addresses(&inner, &host, &addrs)?;
            Ok(Box::new(allowed.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// The addresses of `host` that may be connected to: any for a proxy, loopback for `localhost` when allowed,
/// public ones otherwise. An error when none is left.
fn allowed_addresses(
    inner: &Inner,
    host: &str,
    addrs: &[SocketAddr],
) -> Result<Vec<SocketAddr>, String> {
    let name = normalize(host);
    if inner.proxy_hosts.contains(&name) || inner.is_user_host(&name) {
        return Ok(addrs.to_vec());
    }
    let local = inner.loopback && name == "localhost";
    let allowed: Vec<SocketAddr> = addrs
        .iter()
        .copied()
        .filter(|a| {
            if local {
                a.ip().is_loopback()
            } else {
                is_public(a.ip())
            }
        })
        .collect();
    if allowed.is_empty()
        && let Some(first) = addrs.first()
    {
        return Err(format!(
            "{host} points to a private or local address ({}), which isn't reached by name",
            first.ip()
        ));
    }
    Ok(allowed)
}

/// Whether `ip` is on the public internet: not loopback, private, link-local, shared, multicast, NAT64,
/// 6to4, Teredo, documentation, or other RFC 6890 non-global ranges.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || a == 0
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 192 && b == 88 && c == 99)
                || (a == 198 && (b == 18 || b == 19))
                || a >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let segs = v6.segments();
            // Only global unicast (2000::/3) can be public; this automatically blocks ::/96,
            // ::ffff:0:0:0/96, 64:ff9b::/96 & 64:ff9b:1::/48 (NAT64), 100::/64, fc00::/7, fe80::/10,
            // fec0::/10, and ff00::/8.
            if (segs[0] & 0xe000) != 0x2000 {
                return false;
            }
            // Exclude special-use ranges inside 2000::/3: Teredo (2001::/32), benchmarking (2001:2::/48),
            // documentation (2001:db8::/32), ORCHID/IETF protocol assignments (2001::/23), 6to4 (2002::/16).
            if (segs[0] == 0x2001 && (segs[1] & 0xfe00) == 0x0000)
                || (segs[0] == 0x2001 && segs[1] == 0x0db8)
                || segs[0] == 0x2002
            {
                return false;
            }
            true
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A lookup that knows only `names`.
    fn table(names: &[(&str, &[&str])]) -> Lookup {
        let hosts: Vec<(&str, Vec<IpAddr>)> = names
            .iter()
            .map(|(name, ips)| {
                (
                    *name,
                    ips.iter().map(|ip| ip.parse().expect("ip")).collect(),
                )
            })
            .collect();
        let hosts: Vec<(&str, &[IpAddr])> =
            hosts.iter().map(|(n, ips)| (*n, ips.as_slice())).collect();
        Egress::with_hosts(true, &hosts).inner.lookup.clone()
    }

    /// An [`Egress`] with the proxy `proxy` (for all schemes, `no_proxy` excepted) and the names in `names`.
    pub(crate) fn egress(
        proxy: Option<&str>,
        no_proxy: &str,
        loopback: bool,
        names: &[(&str, &[&str])],
    ) -> Egress {
        let mut matcher = Matcher::builder().no(no_proxy);
        let mut values = Vec::new();
        if let Some(proxy) = proxy {
            matcher = matcher.all(proxy);
            values.push(proxy.to_owned());
        }
        Egress::new(matcher.build(), &values, loopback, table(names))
    }

    fn url(u: &str) -> Url {
        Url::parse(u).expect("url")
    }

    #[tokio::test]
    async fn through_a_proxy_any_private_address_refuses_the_name() {
        let names: &[(&str, &[&str])] = &[
            ("public.example", &["93.184.215.14"]),
            ("mixed.example", &["93.184.215.14", "169.254.169.254"]),
            ("intranet.corp", &["10.1.2.3"]),
        ];
        let proxied = egress(Some("http://proxy.corp:3128"), "", true, names);
        assert_eq!(proxied.check(&url("https://public.example/")).await, Ok(()));
        let refused = proxied
            .check(&url("https://mixed.example/"))
            .await
            .expect_err("one private address is enough");
        assert!(refused.contains("169.254.169.254"), "{refused}");
        assert!(proxied.check(&url("https://intranet.corp/")).await.is_err());
        assert_eq!(
            proxied.check(&url("https://unknown.example/")).await,
            Ok(()),
            "the proxy may know names this machine doesn't"
        );
        // Without a proxy the resolver keeps only the public addresses.
        let direct = egress(None, "", true, names);
        assert_eq!(direct.check(&url("https://mixed.example/")).await, Ok(()));
        let public = allowed_addresses(
            &direct.inner,
            "mixed.example",
            &[
                SocketAddr::new("93.184.215.14".parse().expect("ip"), 443),
                SocketAddr::new("169.254.169.254".parse().expect("ip"), 443),
            ],
        )
        .expect("one is public");
        assert_eq!(public.len(), 1);
        assert!(
            allowed_addresses(
                &direct.inner,
                "intranet.corp",
                &[SocketAddr::new("10.1.2.3".parse().expect("ip"), 80)]
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn only_the_host_the_user_named_may_be_on_their_network() {
        let names: &[(&str, &[&str])] = &[("nas.lan", &["10.1.2.3"]), ("other.lan", &["10.1.2.4"])];
        let ip = |a: &str| [SocketAddr::new(a.parse().expect("ip"), 80)];
        let direct = egress(None, "", false, names).reaching("NAS.lan.");
        assert_eq!(
            allowed_addresses(&direct.inner, "nas.lan", &ip("10.1.2.3")),
            Ok(ip("10.1.2.3").to_vec())
        );
        assert!(allowed_addresses(&direct.inner, "other.lan", &ip("10.1.2.4")).is_err());
        let proxied = egress(Some("http://proxy.corp:3128"), "", false, names).reaching("nas.lan");
        assert_eq!(proxied.check(&url("http://nas.lan/")).await, Ok(()));
        assert!(proxied.check(&url("http://other.lan/")).await.is_err());
        for literal in ["10.1.2.3", "[fd00::1]"] {
            let host = literal.trim_matches(['[', ']']);
            let e = egress(None, "", false, names).reaching(host);
            assert_eq!(e.check(&url(&format!("http://{literal}/"))).await, Ok(()));
            assert!(e.check(&url("http://10.1.2.4/")).await.is_err());
        }
    }

    #[tokio::test]
    async fn the_proxy_host_is_reached_only_as_the_proxy() {
        let names: &[(&str, &[&str])] = &[("proxy.corp", &["10.1.2.3"])];
        // NO_PROXY sends requests to the proxy's host directly, where the resolver would let its private address
        // through: only the check stands in the way.
        let e = egress(Some("http://proxy.corp:3128"), "proxy.corp", true, names);
        for target in ["http://proxy.corp:22/", "https://PROXY.corp./admin"] {
            let refused = e.check(&url(target)).await.expect_err(target);
            assert!(refused.contains("is the proxy"), "{refused}");
        }
        // The connection to the proxy itself resolves it to its private address.
        let addrs = [SocketAddr::new("10.1.2.3".parse().expect("ip"), 3128)];
        assert_eq!(
            allowed_addresses(&e.inner, "proxy.corp", &addrs),
            Ok(addrs.to_vec())
        );
    }

    #[tokio::test]
    async fn localhost_through_a_remote_proxy_is_refused() {
        let remote = egress(Some("http://proxy.corp:3128"), "", true, &[]);
        for target in [
            "http://localhost:8080/",
            "http://127.0.0.1:8080/",
            "http://[::1]/",
        ] {
            let refused = remote.check(&url(target)).await.expect_err(target);
            assert!(refused.contains("proxy's own machine"), "{refused}");
        }
        let excluded = egress(
            Some("http://proxy.corp:3128"),
            "localhost,127.0.0.1",
            true,
            &[],
        );
        assert_eq!(
            excluded.check(&url("http://localhost:8080/")).await,
            Ok(()),
            "NO_PROXY sends it directly"
        );
        let local = egress(Some("http://127.0.0.1:3128"), "", true, &[]);
        assert_eq!(local.check(&url("http://localhost:8080/")).await, Ok(()));
        let no_loopback = egress(None, "", false, &[]);
        assert!(
            no_loopback
                .check(&url("http://localhost:8080/"))
                .await
                .is_err()
        );
        assert!(no_loopback.check(&url("http://127.0.0.1/")).await.is_err());
    }

    #[tokio::test]
    async fn private_literals_are_refused() {
        let e = egress(None, "", true, &[]);
        assert!(
            e.check(&url("http://169.254.169.254/latest/"))
                .await
                .is_err()
        );
        assert!(e.check(&url("http://[64:ff9b::a9fe:a9fe]/")).await.is_err());
        assert_eq!(e.check(&url("https://93.184.215.14/")).await, Ok(()));
        assert_eq!(e.check(&url("http://127.0.0.1:3000/")).await, Ok(()));
    }

    #[test]
    fn proxies_keep_their_credentials_and_honour_no_proxy() {
        let e = egress(
            Some("http://user:p%40ss@proxy.corp:3128"),
            "docs.rs",
            true,
            &[],
        );
        let proxy = e.proxy_for(&url("https://example.com/")).expect("proxied");
        assert_eq!(proxy.host_str(), Some("proxy.corp"));
        assert_eq!(proxy.username(), "user");
        assert_eq!(proxy.password(), Some("p%40ss"));
        assert_eq!(e.proxy_for(&url("https://docs.rs/serde")), None);
        assert_eq!(e.inner.proxy_hosts, ["proxy.corp"]);
    }

    #[test]
    fn only_public_addresses_count_as_public() {
        for ip in ["93.184.216.34", "2606:4700::1111", "8.8.8.8"] {
            assert!(is_public(ip.parse().expect("ip")), "{ip}");
        }
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "198.18.0.1",
            "192.0.2.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "224.0.0.1",
            "64:ff9b::169.254.169.254",
            "::127.0.0.1",
            "2001:db8::1",
            "2002:c000:204::1",
            "2001::1",
        ] {
            assert!(!is_public(ip.parse().expect("ip")), "{ip}");
        }
    }
}

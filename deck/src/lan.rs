//! Hosts on the user's own network: what counts as one, input-bound `hosts` entries, and the
//! name lookup that pins a request to the address it checked (no DNS rebinding).
//!
//! - A LAN host is `localhost`, a loopback or private IPv4 literal (127/8, 10/8, 172.16/12,
//!   192.168/16, link-local 169.254/16 except the cloud metadata address 169.254.169.254) or a
//!   `<labels>.local` name. Plain `http` is allowed only to such a host
//!   ([`crate::scope::parse_url`]).
//! - A block's `hosts` entry may be exactly `{input.<name>}`: the control's value for that input
//!   is the host, and it must be a LAN host ([`check_host_value`]); a public host still needs a
//!   literal entry.
//! - A `.local` name is looked up once per request on the worker thread, within
//!   [`LOOKUP_DEADLINE`]; every address it gives must be loopback or private, and curl is pinned
//!   to the first IPv4 one (`resolve = host:port:addr` in its config), so it never looks the
//!   name up again and cannot reach a public address the name later points at.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

/// How long one name lookup may take.
pub const LOOKUP_DEADLINE: Duration = Duration::from_secs(2);
/// The cloud metadata address (link-local, but never a LAN service a block should reach).
pub const METADATA_V4: Ipv4Addr = Ipv4Addr::new(169, 254, 169, 254);

/// Most lookups in flight at once. A lookup that misses its deadline keeps its thread until the
/// system resolver gives up; this bounds how many such threads can pile up.
pub const MAX_LOOKUPS: usize = 4;

/// A loopback or private IPv4 address: 127/8, 10/8, 172.16/12, 192.168/16, 169.254/16.
pub fn private_v4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local()
}

/// An address a LAN name may resolve to: a [`private_v4`] one, or IPv6 loopback (`::1`),
/// link-local (`fe80::/10`) or unique local (`fc00::/7`); an IPv4-mapped IPv6 address counts as
/// its IPv4 address.
pub fn private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => private_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => private_v4(v4),
            None => {
                let first = v6.segments()[0];
                v6 == Ipv6Addr::LOCALHOST
                    || (first & 0xffc0) == 0xfe80
                    || (first & 0xfe00) == 0xfc00
            }
        },
    }
}

/// `<labels>.local`: letters, digits and `-` in labels of 1 to 63 characters, no label starting
/// or ending with `-`, at most 253 characters in all. Lower case only (callers lower it).
pub fn local_name(host: &str) -> bool {
    let Some(stem) = host.strip_suffix(".local") else {
        return false;
    };
    host.len() <= 253
        && !stem.is_empty()
        && stem.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

/// A host plain http may reach and an input may name: `localhost`, a [`private_v4`] dotted quad
/// other than [`METADATA_V4`] or a [`local_name`]. `host` is lower case, without brackets or a
/// port.
pub fn is_lan_host(host: &str) -> bool {
    host == "localhost"
        || host
            .parse::<Ipv4Addr>()
            .is_ok_and(|ip| private_v4(ip) && ip != METADATA_V4)
        || host.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback())
        || local_name(host)
}

/// Check a control's value for an input-bound `hosts` entry: a LAN host written as a bare host
/// (no scheme, user name, port, path or IPv6 literal). Returns it in lower case.
pub fn check_host_value(value: &str) -> Result<String, String> {
    let host = value.trim().to_ascii_lowercase();
    if host.is_empty() {
        return Err("is empty".into());
    }
    if host.contains('@') {
        return Err(format!("'{value}' must not have a user name"));
    }
    if host.contains(':') || host.contains('[') {
        return Err(format!(
            "'{value}' must be a bare host: no port, no IPv6 address (the URL carries the port)"
        ));
    }
    if !host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return Err(format!("'{value}' is not a host name"));
    }
    if host.parse::<Ipv4Addr>() == Ok(METADATA_V4) {
        return Err(format!(
            "'{value}' is the cloud metadata address, which is never allowed"
        ));
    }
    if host == "localhost" || host.parse::<Ipv4Addr>().is_ok_and(private_v4) || local_name(&host) {
        Ok(host)
    } else {
        Err(format!(
            "'{value}' must be on your network: localhost, a private IPv4 address \
             (10.x, 172.16-31.x, 192.168.x, 169.254.x, 127.x) or a .local name"
        ))
    }
}

/// The input an input-bound `hosts` entry names: `Some("host")` for exactly `{input.host}`.
pub fn host_placeholder(entry: &str) -> Option<&str> {
    let name = entry.strip_prefix("{input.")?.strip_suffix('}')?;
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    ok.then_some(name)
}

/// A `hosts` entry for people: a literal host as is; an input-bound one says who picks it.
pub fn describe_host(entry: &str) -> String {
    match host_placeholder(entry) {
        Some(name) => format!("a host you choose on your network (input `{name}`)"),
        None => entry.to_string(),
    }
}

/// Looks names up: the system resolver (`getaddrinfo`) in the daemon, a fixed table in tests.
#[derive(Clone)]
pub struct Resolver {
    lookup: Arc<dyn Fn(&str) -> Result<Vec<IpAddr>, String> + Send + Sync>,
    in_flight: Arc<AtomicUsize>,
}

impl std::fmt::Debug for Resolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Resolver")
    }
}

impl Default for Resolver {
    fn default() -> Resolver {
        Resolver::system()
    }
}

impl Resolver {
    /// The system resolver (`getaddrinfo` through std), so `.local` names go through nss-mdns
    /// like they do for every other program.
    pub fn system() -> Resolver {
        Resolver::from_fn(|host| {
            (host, 0u16)
                .to_socket_addrs()
                .map(|addrs| addrs.map(|a| a.ip()).collect())
                .map_err(|_| "could not resolve the host".to_string())
        })
    }

    /// A resolver that answers from `table` only (tests: never real DNS).
    pub fn table(table: HashMap<String, Vec<IpAddr>>) -> Resolver {
        Resolver::from_fn(move |host| {
            table
                .get(host)
                .cloned()
                .ok_or_else(|| "could not resolve the host".to_string())
        })
    }

    /// A resolver from any lookup function (tests).
    pub fn from_fn(
        f: impl Fn(&str) -> Result<Vec<IpAddr>, String> + Send + Sync + 'static,
    ) -> Resolver {
        Resolver {
            lookup: Arc::new(f),
            in_flight: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Look `host` up on a helper thread and wait at most `deadline`. Blocking: call it on a
    /// worker, never the daemon loop.
    pub fn lookup(&self, host: &str, deadline: Duration) -> Result<Vec<IpAddr>, String> {
        if self.in_flight.fetch_add(1, Ordering::SeqCst) >= MAX_LOOKUPS {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            return Err("too many name lookups at once".into());
        }
        let (tx, rx) = mpsc::channel();
        let lookup = self.lookup.clone();
        let in_flight = self.in_flight.clone();
        let name = host.to_string();
        std::thread::spawn(move || {
            let got = lookup(&name);
            in_flight.fetch_sub(1, Ordering::SeqCst);
            let _ = tx.send(got);
        });
        rx.recv_timeout(deadline)
            .unwrap_or_else(|_| Err("the name lookup timed out".into()))
    }

    /// Where a request to `host` must go: `Ok(None)` when curl may connect as is (an IP literal,
    /// `localhost`, or a host that is not a LAN name), `Ok(Some(ip))` for a `.local` name whose
    /// every address is loopback or private (the first IPv4 one is returned for pinning), and an
    /// error when any address is public or there is no IPv4 one.
    pub fn pin(&self, host: &str) -> Result<Option<Ipv4Addr>, String> {
        if !local_name(host) {
            return Ok(None);
        }
        let addrs = self.lookup(host, LOOKUP_DEADLINE)?;
        if addrs.is_empty() {
            return Err("could not resolve the host".into());
        }
        let metadata = |ip: &IpAddr| match ip {
            IpAddr::V4(v4) => *v4 == METADATA_V4,
            IpAddr::V6(v6) => v6.to_ipv4_mapped() == Some(METADATA_V4),
        };
        if addrs.iter().any(|ip| !private_ip(*ip) || metadata(ip)) {
            return Err(format!(
                "{host} resolves to an address outside your network; refused"
            ));
        }
        addrs
            .iter()
            .find_map(|ip| match ip {
                IpAddr::V4(v4) => Some(*v4),
                IpAddr::V6(v6) => v6.to_ipv4_mapped(),
            })
            .map(Some)
            .ok_or_else(|| format!("{host} has no IPv4 address"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_hosts() {
        for ok in [
            "localhost",
            "127.0.0.1",
            "10.0.0.2",
            "172.16.4.1",
            "172.31.255.255",
            "192.168.1.20",
            "169.254.10.10",
            "ha.local",
            "living-room.ha.local",
        ] {
            assert!(is_lan_host(ok), "{ok}");
            assert_eq!(check_host_value(ok).as_deref(), Ok(ok), "{ok}");
        }
        assert_eq!(check_host_value(" HA.Local ").as_deref(), Ok("ha.local"));
        for bad in [
            "8.8.8.8",
            "172.32.0.1",
            "100.64.0.1",
            "0.0.0.0",
            "example.com",
            "ha.local.",
            ".local",
            "-x.local",
            "x-.local",
            "a..local",
            "ha_x.local",
            "homeassistant",
            "10.1",
            "2130706433",
            "0x7f.1",
            "localhost.example.com",
        ] {
            assert!(!is_lan_host(bad), "{bad}");
            assert!(check_host_value(bad).is_err(), "{bad}");
        }
        for (bad, why) in [
            ("", "empty"),
            ("ha.local:8123", "no port"),
            ("[::1]", "no port, no IPv6"),
            ("fe80::1", "no IPv6"),
            ("user@ha.example.local", "user name"), // privacy-ok: a refused host value, not an address
            ("http://ha.local", "bare host"),
            ("ha.local/x", "not a host name"),
            ("169.254.169.254", "cloud metadata"),
        ] {
            let e = check_host_value(bad).unwrap_err();
            assert!(e.contains(why.split(", ").next().unwrap()), "{bad}: {e}");
        }
    }

    #[test]
    fn private_addresses() {
        for ok in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.1",
            "169.254.1.1",
            "::1",
            "fe80::1",
            "fd00::5",
            "::ffff:192.168.1.1",
        ] {
            assert!(private_ip(ok.parse().unwrap()), "{ok}");
        }
        for bad in [
            "8.8.8.8",
            "100.64.0.1",
            "0.0.0.0",
            "2001:db8::1",
            "::ffff:8.8.8.8",
            "::",
            "ff02::1",
        ] {
            assert!(!private_ip(bad.parse().unwrap()), "{bad}");
        }
    }

    #[test]
    fn placeholders_and_descriptions() {
        assert_eq!(host_placeholder("{input.host}"), Some("host"));
        assert_eq!(host_placeholder("{input.ha_host}"), Some("ha_host"));
        assert_eq!(host_placeholder("{input.host}.example.com"), None);
        assert_eq!(host_placeholder("x.{input.host}"), None);
        assert_eq!(host_placeholder("{state.host}"), None);
        assert_eq!(host_placeholder("{input.}"), None);
        assert_eq!(host_placeholder("api.github.com"), None);
        assert_eq!(
            describe_host("{input.host}"),
            "a host you choose on your network (input `host`)"
        );
        assert_eq!(describe_host("api.github.com"), "api.github.com");
    }

    fn table(entries: &[(&str, &[&str])]) -> Resolver {
        Resolver::table(
            entries
                .iter()
                .map(|(h, ips)| {
                    (
                        h.to_string(),
                        ips.iter().map(|i| i.parse().unwrap()).collect(),
                    )
                })
                .collect(),
        )
    }

    #[test]
    fn pinning_refuses_public_answers() {
        let r = table(&[
            ("ha.local", &["192.168.1.20"]),
            ("v6first.local", &["fe80::2", "10.0.0.9"]),
            ("evil.local", &["8.8.8.8"]),
            ("mixed.local", &["192.168.1.20", "203.0.113.5"]),
            ("v6only.local", &["fd00::1"]),
            ("mapped.local", &["::ffff:93.184.216.34"]),
            ("meta.local", &["169.254.169.254"]),
            ("empty.local", &[]),
        ]);
        assert_eq!(r.pin("ha.local"), Ok(Some("192.168.1.20".parse().unwrap())));
        assert_eq!(
            r.pin("v6first.local"),
            Ok(Some("10.0.0.9".parse().unwrap()))
        );
        for bad in ["evil.local", "mixed.local", "mapped.local", "meta.local"] {
            let e = r.pin(bad).unwrap_err();
            assert!(e.contains("outside your network"), "{bad}: {e}");
        }
        assert!(r.pin("v6only.local").unwrap_err().contains("no IPv4"));
        assert!(r.pin("empty.local").is_err());
        assert!(r.pin("missing.local").is_err());
        // Literals and non-LAN names are not looked up at all.
        let never = Resolver::from_fn(|h| panic!("looked up {h}"));
        assert_eq!(never.pin("192.168.1.2"), Ok(None));
        assert_eq!(never.pin("localhost"), Ok(None));
        assert_eq!(never.pin("api.github.com"), Ok(None));
    }

    #[test]
    fn a_slow_lookup_meets_its_deadline_and_lookups_are_capped() {
        let gate = Arc::new(std::sync::Mutex::new(()));
        let held = gate.lock().unwrap();
        let g = gate.clone();
        let r = Resolver::from_fn(move |_| {
            let _wait = g.lock().unwrap();
            Ok(vec!["10.0.0.1".parse().unwrap()])
        });
        let started = std::time::Instant::now();
        let e = r
            .lookup("slow.local", Duration::from_millis(100))
            .unwrap_err();
        assert!(e.contains("timed out"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(1));
        for _ in 1..MAX_LOOKUPS {
            assert!(r.lookup("slow.local", Duration::from_millis(10)).is_err());
        }
        let e = r
            .lookup("slow.local", Duration::from_millis(10))
            .unwrap_err();
        assert!(e.contains("too many"), "{e}");
        drop(held);
        // Once the stuck lookups finish, lookups work again.
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while r.in_flight.load(Ordering::SeqCst) > 0 && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(r.lookup("slow.local", Duration::from_secs(1)).is_ok());
    }
}

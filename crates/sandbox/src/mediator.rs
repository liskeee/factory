use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rustix::process::Signal;

use crate::relay::bridge;

const HEADER_LIMIT: usize = 8192;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PLAIN_HTTP_REFUSAL: &str = "The factory network mediator speaks HTTP CONNECT only. Plain http:// requests are not supported; use an https:// address.\n";

const NON_PUBLIC_V4: [(Ipv4Addr, u8); 15] = [
    (Ipv4Addr::new(0, 0, 0, 0), 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(192, 88, 99, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
];
const GLOBAL_UNICAST_V6: (Ipv6Addr, u8) = (Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3);
const NON_PUBLIC_V6: [(Ipv6Addr, u8); 4] = [
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23),
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32),
    (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16),
    (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20),
];

#[derive(Clone, Debug, Default)]
pub struct HostNetworks {
    pub v4: Vec<(Ipv4Addr, u8)>,
    pub v6: Vec<(Ipv6Addr, u8)>,
}

impl HostNetworks {
    pub fn read() -> HostNetworks {
        let text = |path: &str| fs::read_to_string(path).unwrap_or_default();
        let mut networks = HostNetworks::default();
        networks.v4.extend(connected_v4(&text("/proc/net/route")));
        networks.v4.extend(local_v4(&text("/proc/net/fib_trie")));
        networks
            .v6
            .extend(addresses_v6(&text("/proc/net/if_inet6")));
        networks
            .v6
            .extend(connected_v6(&text("/proc/net/ipv6_route")));
        networks
    }

    fn contain(&self, address: IpAddr) -> bool {
        match address {
            IpAddr::V4(address) => self
                .v4
                .iter()
                .any(|&(network, prefix)| within_v4(address, network, prefix)),
            IpAddr::V6(address) => self
                .v6
                .iter()
                .any(|&(network, prefix)| within_v6(address, network, prefix)),
        }
    }
}

pub fn permitted(address: IpAddr, host: &HostNetworks) -> bool {
    public(address) && !host.contain(address)
}

pub fn refused_address(addresses: &[SocketAddr], host: &HostNetworks) -> Option<IpAddr> {
    addresses
        .iter()
        .map(SocketAddr::ip)
        .find(|address| !permitted(*address, host))
}

fn public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => !NON_PUBLIC_V4
            .iter()
            .any(|&(network, prefix)| within_v4(address, network, prefix)),
        IpAddr::V6(address) => {
            let (global, prefix) = GLOBAL_UNICAST_V6;
            within_v6(address, global, prefix)
                && !NON_PUBLIC_V6
                    .iter()
                    .any(|&(network, prefix)| within_v6(address, network, prefix))
        }
    }
}

fn within_v4(address: Ipv4Addr, network: Ipv4Addr, prefix: u8) -> bool {
    let mask = u32::MAX
        .checked_shl(32 - u32::from(prefix.min(32)))
        .unwrap_or(0);
    u32::from(address) & mask == u32::from(network) & mask
}

fn within_v6(address: Ipv6Addr, network: Ipv6Addr, prefix: u8) -> bool {
    let mask = u128::MAX
        .checked_shl(128 - u32::from(prefix.min(128)))
        .unwrap_or(0);
    u128::from(address) & mask == u128::from(network) & mask
}

fn connected_v4(route: &str) -> Vec<(Ipv4Addr, u8)> {
    route
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let hex = |index: usize| u32::from_str_radix(fields.get(index)?, 16).ok();
            let (destination, gateway, mask) = (hex(1)?, hex(2)?, hex(7)?);
            (gateway == 0 && mask != 0).then(|| {
                (
                    Ipv4Addr::from(destination.to_le_bytes()),
                    mask.count_ones() as u8,
                )
            })
        })
        .collect()
}

fn local_v4(fib_trie: &str) -> Vec<(Ipv4Addr, u8)> {
    let mut last = None;
    let mut found = Vec::new();
    for line in fib_trie.lines() {
        let line = line.trim();
        if let Some(address) = line.strip_prefix("|-- ") {
            last = address.parse::<Ipv4Addr>().ok();
        } else if line == "/32 host LOCAL"
            && let Some(address) = last
        {
            found.push((address, 32));
        }
    }
    found
}

fn hex_v6(text: &str) -> Option<Ipv6Addr> {
    (text.len() == 32)
        .then(|| u128::from_str_radix(text, 16).ok().map(Ipv6Addr::from))
        .flatten()
}

fn addresses_v6(if_inet6: &str) -> Vec<(Ipv6Addr, u8)> {
    if_inet6
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let address = hex_v6(fields.first()?)?;
            let prefix = u8::from_str_radix(fields.get(2)?, 16).ok()?;
            Some((address, prefix))
        })
        .collect()
}

fn connected_v6(ipv6_route: &str) -> Vec<(Ipv6Addr, u8)> {
    ipv6_route
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let destination = hex_v6(fields.first()?)?;
            let prefix = u8::from_str_radix(fields.get(1)?, 16).ok()?;
            let next_hop = hex_v6(fields.get(4)?)?;
            (prefix != 0 && next_hop.is_unspecified()).then_some((destination, prefix))
        })
        .collect()
}

pub(crate) fn read_header(stream: &mut impl Read) -> io::Result<Option<String>> {
    let mut header = Vec::new();
    let mut byte = [0u8; 1];
    while !header.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte)? == 0 {
            if header.is_empty() {
                return Ok(None);
            }
            return Err(io::Error::other("the request ended inside its header"));
        }
        header.push(byte[0]);
        if header.len() > HEADER_LIMIT {
            return Err(io::Error::other("the request header is too long"));
        }
    }
    String::from_utf8(header)
        .map(Some)
        .map_err(|_| io::Error::other("the request header is not text"))
}

pub fn serve(socket: &Path, parent: &str, refused: Vec<String>) -> io::Result<()> {
    rustix::process::set_parent_process_death_signal(Some(Signal::KILL))?;
    let parent: i32 = parent
        .parse()
        .map_err(|_| io::Error::other("the parent of the mediator is not a process id"))?;
    if rustix::process::getppid().map(|pid| pid.as_raw_nonzero().get()) != Some(parent) {
        return Err(io::Error::other(
            "the executor that started the mediator is gone",
        ));
    }
    let listener = UnixListener::bind(socket)?;
    let refused = Arc::new(refused);
    for client in listener.incoming() {
        let client = match client {
            Ok(client) => client,
            // one that may open no more files is told so at once and again, until some of its connections have ended
            Err(error) => {
                crate::log(&format!("cannot take a connection: {error}"));
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        let refused = Arc::clone(&refused);
        // `thread::spawn` would panic where the system refuses a thread, and end the mediator and the session with it
        let served = thread::Builder::new().spawn(move || handle(client, &refused));
        if let Err(error) = served {
            crate::log(&format!("refused a connection: {error}"));
        }
    }
    Ok(())
}

fn handle(mut client: UnixStream, refused: &[String]) {
    if client.set_read_timeout(Some(REQUEST_TIMEOUT)).is_err() {
        return;
    }
    let header = match read_header(&mut client) {
        Ok(Some(header)) => header,
        Ok(None) => return,
        Err(error) => {
            crate::log(&format!("refused a request: {error}"));
            return;
        }
    };
    let request = header.lines().next().unwrap_or_default();
    let mut parts = request.split(' ');
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if method != "CONNECT" {
        crate::log(&format!(
            "refused {method} {target}: the mediator speaks CONNECT only"
        ));
        respond(&mut client, "405 Method Not Allowed", PLAIN_HTTP_REFUSAL);
        return;
    }
    match open(target, refused) {
        Ok((upstream, address)) => {
            crate::log(&format!("allowed CONNECT {target} via {address}"));
            let established = client
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .and_then(|()| client.set_read_timeout(None));
            if established.is_ok() {
                bridge(client, upstream);
            }
        }
        Err(reason) => {
            crate::log(&format!("refused CONNECT {target}: {reason}"));
            respond(&mut client, "403 Forbidden", &format!("{reason}\n"));
        }
    }
}

fn respond(client: &mut UnixStream, status: &str, body: &str) {
    let _ = write!(
        client,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn destination(target: &str) -> Result<(String, u16), String> {
    let (host, port) = match target.strip_prefix('[') {
        Some(rest) => {
            let (host, port) = rest
                .split_once("]:")
                .ok_or_else(|| format!("{target} is not host:port"))?;
            host.parse::<Ipv6Addr>()
                .map_err(|_| format!("{host} is not an IPv6 address"))?;
            (host, port)
        }
        None => {
            let (host, port) = target
                .rsplit_once(':')
                .ok_or_else(|| format!("{target} is not host:port"))?;
            let name = !host.is_empty()
                && host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte));
            if !name {
                return Err(format!("{host} is not a host name"));
            }
            (host, port)
        }
    };
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| format!("{port} is not a port"))?;
    Ok((host.to_string(), port))
}

fn open(target: &str, refused: &[String]) -> Result<(TcpStream, SocketAddr), String> {
    let (host, port) = destination(target)?;
    if refused_host(&host, refused) {
        return Err(format!("{host} is refused for this session"));
    }
    let addresses: Vec<SocketAddr> = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|error| format!("cannot resolve {host}: {error}"))?
        .collect();
    if addresses.is_empty() {
        return Err(format!("{host} resolves to no address"));
    }
    if let Some(address) = refused_address(&addresses, &HostNetworks::read()) {
        return Err(if host.parse::<IpAddr>().is_ok() {
            format!("{address} is not a public address")
        } else {
            format!("{host} resolves to {address}, which is not a public address")
        });
    }
    addresses
        .iter()
        .find_map(|address| {
            TcpStream::connect_timeout(address, CONNECT_TIMEOUT)
                .ok()
                .map(|stream| (stream, *address))
        })
        .ok_or_else(|| format!("no address of {host} answered"))
}

fn refused_host(host: &str, refused: &[String]) -> bool {
    let host = host.trim_end_matches('.');
    refused
        .iter()
        .any(|refused| refused.eq_ignore_ascii_case(host))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_host_is_matched_whole_and_in_any_case() {
        let refused = vec!["auth.example.com".to_string()];
        for host in ["auth.example.com", "AUTH.example.com", "auth.example.com."] {
            assert!(refused_host(host, &refused), "{host}");
        }
        for host in ["example.com", "xauth.example.com", "auth.example.com.evil"] {
            assert!(!refused_host(host, &refused), "{host}");
        }
    }

    fn address(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn only_public_addresses_outside_the_host_networks_pass() {
        let none = HostNetworks::default();
        for public in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(permitted(address(public), &none), "{public}");
        }
        for private in [
            "10.0.0.1",
            "127.0.0.1",
            "172.17.0.1",
            "192.168.1.1",
            "100.64.0.1",
            "169.254.1.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fd00::1",
            "fe80::1",
            "ff02::1",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2001:db8::1",
            "2002:a00:1::1",
        ] {
            assert!(!permitted(address(private), &none), "{private}");
        }
        let host = HostNetworks {
            v4: vec![(Ipv4Addr::new(8, 8, 8, 0), 24)],
            v6: vec![(address_v6("2a01:4f8::"), 32)],
        };
        assert!(!permitted(address("8.8.8.8"), &host));
        assert!(permitted(address("8.8.4.4"), &host));
        assert!(!permitted(address("2a01:4f8::1"), &host));
    }

    fn address_v6(text: &str) -> Ipv6Addr {
        text.parse().unwrap()
    }

    #[test]
    fn one_non_public_address_refuses_the_whole_answer() {
        let mixed: Vec<SocketAddr> = ["8.8.8.8:443", "10.0.0.1:443"]
            .iter()
            .map(|text| text.parse().unwrap())
            .collect();
        assert_eq!(
            refused_address(&mixed, &HostNetworks::default()),
            Some(address("10.0.0.1"))
        );
        assert_eq!(refused_address(&mixed[..1], &HostNetworks::default()), None);
    }

    #[test]
    fn host_networks_come_from_the_route_tables_and_the_interfaces() {
        let route = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
            ens18\t00000000\t0132A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
            docker0\t000011AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n";
        assert_eq!(
            connected_v4(route),
            vec![(Ipv4Addr::new(172, 17, 0, 0), 16)]
        );
        let fib = "Local:\n  +-- 0.0.0.0/0 3 0 5\n     |-- 203.0.113.7\n        /32 host LOCAL\n     |-- 203.0.113.255\n        /32 link BROADCAST\n";
        assert_eq!(local_v4(fib), vec![(Ipv4Addr::new(203, 0, 113, 7), 32)]);
        let inet6 = "2a0104f8000000000000000000000002 02 40 00 00 eth0\n";
        assert_eq!(addresses_v6(inet6), vec![(address_v6("2a01:4f8::2"), 64)]);
        let routes = "2a0104f8000000000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001 eth0\n\
            00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000400 00000001 00000000 00000003 eth0\n";
        assert_eq!(connected_v6(routes), vec![(address_v6("2a01:4f8::"), 64)]);
    }

    #[test]
    fn a_destination_is_a_host_name_or_an_address_and_a_port() {
        assert_eq!(
            destination("registry.npmjs.org:443"),
            Ok(("registry.npmjs.org".into(), 443))
        );
        assert_eq!(destination("[::1]:22"), Ok(("::1".into(), 22)));
        for refused in ["host", "host:0", "ho st:1", "[nope]:1", ":443", "a/b:1"] {
            assert!(destination(refused).is_err(), "{refused}");
        }
    }
}

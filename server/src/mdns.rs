use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket as StdUdpSocket};

use tokio::net::UdpSocket;

pub const MDNS_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const MDNS_PORT: u16 = 5353;
pub const MDNS_SERVICE_TYPE: &str = "_waboocast._tcp.local.";
pub const MDNS_INSTANCE_NAME: &str = "WabooCast._waboocast._tcp.local.";
pub const MDNS_HOST_NAME: &str = "waboocast.local.";
const DNS_SD_META_QUERY: &str = "_services._dns-sd._udp.local.";

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const CLASS_IN: u16 = 1;
const CLASS_IN_CACHE_FLUSH: u16 = 0x8001;
const TTL_SECS: u32 = 120;

/// Returns true if `ip` belongs to the Tailscale CGNAT range `100.64.0.0/10`.
pub fn is_tailscale_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (b & 0b1100_0000) == 64
}

/// Detects the machine's active Tailscale IPv4 address via the OS routing table without sending packets.
pub fn detect_tailscale_ipv4() -> Option<Ipv4Addr> {
    let sock = StdUdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("100.100.100.100:53").ok()?;
    match sock.local_addr().ok()? {
        std::net::SocketAddr::V4(v4) if is_tailscale_ipv4(*v4.ip()) => Some(*v4.ip()),
        _ => None,
    }
}

/// Detects the machine's active LAN IPv4 address without sending network traffic.
pub fn detect_lan_ipv4() -> Ipv4Addr {
    let probe = StdUdpSocket::bind("0.0.0.0:0").ok().and_then(|sock| {
        sock.connect("8.8.8.8:80").ok()?;
        match sock.local_addr().ok()? {
            std::net::SocketAddr::V4(v4) if !v4.ip().is_loopback() => Some(*v4.ip()),
            _ => None,
        }
    });
    probe.unwrap_or(Ipv4Addr::LOCALHOST)
}

fn push_dns_name(buf: &mut Vec<u8>, name: &str) {
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            continue;
        }
        buf.push(label.len() as u8);
        buf.extend_from_slice(label.as_bytes());
    }
    buf.push(0);
}

fn push_rr_header(buf: &mut Vec<u8>, name: &str, rr_type: u16, rr_class: u16, ttl: u32, rdlen: u16) {
    push_dns_name(buf, name);
    buf.extend_from_slice(&rr_type.to_be_bytes());
    buf.extend_from_slice(&rr_class.to_be_bytes());
    buf.extend_from_slice(&ttl.to_be_bytes());
    buf.extend_from_slice(&rdlen.to_be_bytes());
}

/// Builds an RFC 6762/6763 mDNS announcement packet with PTR, SRV, TXT, and A records.
pub fn build_service_announcement(ip: Ipv4Addr, port: u16) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(256);
    // Header: ID=0, Flags=0x8400 (Response + Authoritative), QD=0, AN=4, NS=0, AR=0
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0x8400u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&4u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());

    // 1. PTR: _waboocast._tcp.local. -> WabooCast._waboocast._tcp.local.
    let mut ptr_rdata = Vec::new();
    push_dns_name(&mut ptr_rdata, MDNS_INSTANCE_NAME);
    push_rr_header(
        &mut pkt,
        MDNS_SERVICE_TYPE,
        TYPE_PTR,
        CLASS_IN,
        TTL_SECS,
        ptr_rdata.len() as u16,
    );
    pkt.extend_from_slice(&ptr_rdata);

    // 2. SRV: WabooCast._waboocast._tcp.local. -> waboocast.local.:port
    let mut srv_rdata = Vec::new();
    srv_rdata.extend_from_slice(&0u16.to_be_bytes()); // priority
    srv_rdata.extend_from_slice(&0u16.to_be_bytes()); // weight
    srv_rdata.extend_from_slice(&port.to_be_bytes());
    push_dns_name(&mut srv_rdata, MDNS_HOST_NAME);
    push_rr_header(
        &mut pkt,
        MDNS_INSTANCE_NAME,
        TYPE_SRV,
        CLASS_IN_CACHE_FLUSH,
        TTL_SECS,
        srv_rdata.len() as u16,
    );
    pkt.extend_from_slice(&srv_rdata);

    // 3. TXT: path=/, port=<port>
    let txt_entries = ["path=/".to_string(), format!("port={port}")];
    let mut txt_rdata = Vec::new();
    for entry in &txt_entries {
        if entry.len() <= 255 {
            txt_rdata.push(entry.len() as u8);
            txt_rdata.extend_from_slice(entry.as_bytes());
        }
    }
    push_rr_header(
        &mut pkt,
        MDNS_INSTANCE_NAME,
        TYPE_TXT,
        CLASS_IN_CACHE_FLUSH,
        TTL_SECS,
        txt_rdata.len() as u16,
    );
    pkt.extend_from_slice(&txt_rdata);

    // 4. A: waboocast.local. -> ip
    let octets = ip.octets();
    push_rr_header(
        &mut pkt,
        MDNS_HOST_NAME,
        TYPE_A,
        CLASS_IN_CACHE_FLUSH,
        TTL_SECS,
        4,
    );
    pkt.extend_from_slice(&octets);

    pkt
}

fn read_dns_name(pkt: &[u8], mut offset: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut jumped = false;
    let mut end_offset = offset;
    let mut hops = 0usize;

    while offset < pkt.len() && hops < 32 {
        hops += 1;
        let len = pkt[offset];
        if len == 0 {
            if !jumped {
                end_offset = offset + 1;
            }
            return Some((labels.join(".") + ".", end_offset));
        }
        if (len & 0xC0) == 0xC0 {
            if offset + 1 >= pkt.len() {
                return None;
            }
            let ptr = (((len & 0x3F) as usize) << 8) | (pkt[offset + 1] as usize);
            if ptr >= pkt.len() {
                return None;
            }
            if !jumped {
                end_offset = offset + 2;
                jumped = true;
            }
            offset = ptr;
            continue;
        }
        let label_len = len as usize;
        offset += 1;
        if offset + label_len > pkt.len() {
            return None;
        }
        let label = std::str::from_utf8(&pkt[offset..offset + label_len]).ok()?;
        labels.push(label.to_ascii_lowercase());
        offset += label_len;
    }
    None
}

/// Returns true if `packet` is a DNS query asking for WabooCast's mDNS service or host.
pub fn matches_waboocast_query(packet: &[u8]) -> bool {
    if packet.len() < 12 {
        return false;
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    if (flags & 0x8000) != 0 {
        return false; // Response, not a query.
    }
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]);
    let mut offset = 12usize;
    for _ in 0..qdcount {
        let Some((name, next)) = read_dns_name(packet, offset) else {
            return false;
        };
        if next + 4 > packet.len() {
            return false;
        }
        if name == MDNS_SERVICE_TYPE
            || name == DNS_SD_META_QUERY
            || name == MDNS_HOST_NAME
            || name == MDNS_INSTANCE_NAME.to_ascii_lowercase()
        {
            return true;
        }
        offset = next + 4; // QTYPE + QCLASS
    }
    false
}

/// Spawns a lightweight mDNS responder on `224.0.0.251:5353` announcing `_waboocast._tcp.local.`.
pub async fn spawn_mdns_responder(http_port: u16) -> Option<tokio::task::JoinHandle<()>> {
    let socket = match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, MDNS_PORT)).await {
        Ok(s) => s,
        Err(err) => {
            eprintln!("mDNS responder skipped (port 5353 busy: {err}); UDP 45880 discovery remains active");
            return None;
        }
    };

    if let Err(err) = socket.join_multicast_v4(MDNS_MULTICAST_ADDR, Ipv4Addr::UNSPECIFIED) {
        eprintln!("mDNS multicast join skipped ({err}); UDP 45880 discovery remains active");
        return None;
    }

    let lan_ip = detect_lan_ipv4();
    let announcement = build_service_announcement(lan_ip, http_port);
    let mcast_target = SocketAddrV4::new(MDNS_MULTICAST_ADDR, MDNS_PORT);
    let _ = socket.send_to(&announcement, mcast_target).await;

    eprintln!("mDNS advertising {MDNS_SERVICE_TYPE} at {lan_ip}:{http_port}");

    Some(tokio::spawn(async move {
        let mut buf = [0u8; 1500];
        loop {
            let Ok((len, _peer)) = socket.recv_from(&mut buf).await else {
                continue;
            };
            if matches_waboocast_query(&buf[..len]) {
                let _ = socket.send_to(&announcement, mcast_target).await;
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announcement_contains_service_host_port_and_ipv4() {
        let ip = Ipv4Addr::new(192, 168, 1, 55);
        let pkt = build_service_announcement(ip, 8080);
        assert!(pkt.len() > 40);
        assert_eq!(u16::from_be_bytes([pkt[2], pkt[3]]), 0x8400);
        assert_eq!(u16::from_be_bytes([pkt[6], pkt[7]]), 4);
        assert!(pkt.ends_with(&[192, 168, 1, 55]));
        assert!(!matches_waboocast_query(&pkt));
    }

    #[test]
    fn tailscale_ipv4_matches_cgnat_range_only() {
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_tailscale_ipv4(Ipv4Addr::new(100, 63, 255, 255)));
        assert!(!is_tailscale_ipv4(Ipv4Addr::new(100, 128, 0, 1)));
        assert!(!is_tailscale_ipv4(Ipv4Addr::new(192, 168, 1, 10)));
    }

    #[test]
    fn matches_waboocast_query_recognizes_ptr_and_ignores_unrelated() {
        let mut query = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        push_dns_name(&mut query, MDNS_SERVICE_TYPE);
        query.extend_from_slice(&TYPE_PTR.to_be_bytes());
        query.extend_from_slice(&CLASS_IN.to_be_bytes());
        assert!(matches_waboocast_query(&query));

        let mut other = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        push_dns_name(&mut other, "_http._tcp.local.");
        other.extend_from_slice(&TYPE_PTR.to_be_bytes());
        other.extend_from_slice(&CLASS_IN.to_be_bytes());
        assert!(!matches_waboocast_query(&other));
    }
}

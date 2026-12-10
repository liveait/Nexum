//! Explicit tracker selection and independent endpoint authorization for inspection.

use crate::magnet::{self, MagnetInfo};
use std::{
    fmt,
    net::{IpAddr, SocketAddr},
};

use super::udp_tracker;

pub const MAX_ATTEMPTED_PEERS: usize = 4;
const MAX_CONFIGURED_ENDPOINTS: usize = 16;
const MAX_ENDPOINT_BYTES: usize = 53; // Bracketed IPv6, colon, and five port digits.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionError {
    InvalidMagnet,
    MissingTracker,
    InvalidTracker,
    RequestLimit,
}

impl SelectionError {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidMagnet => "invalid_magnet_input",
            Self::MissingTracker => "tracker_index_out_of_range",
            Self::InvalidTracker => "invalid_tracker_endpoint",
            Self::RequestLimit => "tracker_request_limit",
        }
    }
}

pub struct SelectedTracker {
    identity: MagnetInfo,
    endpoint: SocketAddr,
    url_data: Vec<u8>,
}

impl fmt::Debug for SelectedTracker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SelectedTracker(<redacted>)")
    }
}

impl SelectedTracker {
    pub fn identity(&self) -> MagnetInfo {
        self.identity
    }

    pub fn endpoint(&self) -> SocketAddr {
        self.endpoint
    }

    pub fn url_data(&self) -> &[u8] {
        &self.url_data
    }
}

pub fn select(source: &str, index: u64) -> Result<SelectedTracker, SelectionError> {
    let mut index = index;
    let mut selected = None;
    let identity = magnet::parse_parameters(source, |key, value| {
        if key == "tr" && selected.is_none() {
            if index == 0 {
                selected = Some(value);
            } else {
                index -= 1;
            }
        }
    })
    .map_err(|_| SelectionError::InvalidMagnet)?;
    let selected = selected.ok_or(SelectionError::MissingTracker)?;
    let address = selected
        .strip_prefix("udp://")
        .ok_or(SelectionError::InvalidTracker)?;
    let (authority, tail) = address.split_at(address.find(['/', '?']).unwrap_or(address.len()));
    let endpoint = parse_endpoint(authority).ok_or(SelectionError::InvalidTracker)?;
    if !valid_url_data(tail) {
        return Err(SelectionError::InvalidTracker);
    }
    if !udp_tracker::fits_announce(tail.len()) {
        return Err(SelectionError::RequestLimit);
    }
    let parsed = url::Url::parse(&selected).map_err(|_| SelectionError::InvalidTracker)?;
    let host = match parsed.host() {
        Some(url::Host::Ipv4(ip)) => Some(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => Some(IpAddr::V6(ip)),
        Some(url::Host::Domain(host)) => host.parse().ok(),
        None => None,
    };
    if host.map(canonical_ip) != Some(endpoint.ip()) || parsed.port() != Some(endpoint.port()) {
        return Err(SelectionError::InvalidTracker);
    }
    Ok(SelectedTracker {
        identity,
        endpoint,
        url_data: tail.as_bytes().to_vec(),
    })
}

fn valid_url_data(tail: &str) -> bool {
    let mut bytes = tail.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            if !bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit())
                || !bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit())
            {
                return false;
            }
        } else if !byte.is_ascii_alphanumeric() && !b"-._~!$&'()*+,;=:@/?".contains(&byte) {
            return false;
        }
    }
    true
}

fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        IpAddr::V4(_) => ip,
    }
}

fn parse_endpoint(authority: &str) -> Option<SocketAddr> {
    if authority.len() > MAX_ENDPOINT_BYTES || authority.contains('%') {
        return None;
    }
    authorized_address(authority.parse().ok()?)
}

fn authorized_address(endpoint: SocketAddr) -> Option<SocketAddr> {
    if endpoint.port() == 0
        || matches!(endpoint, SocketAddr::V6(v6) if v6.scope_id() != 0 || v6.flowinfo() != 0)
    {
        return None;
    }
    let ip = canonical_ip(endpoint.ip());
    let denied = match ip {
        IpAddr::V4(v4) => matches!(v4.octets()[0], 0 | 224..=255),
        IpAddr::V6(v6) => {
            let segments = v6.segments();
            v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unicast_link_local()
                || (segments[..6] == [0; 6] && !v6.is_loopback())
                || segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0]
                || segments[..3] == [0x64, 0xff9b, 1]
                || segments[0] == 0x2002
                || segments[..2] == [0x2001, 0]
        }
    };
    (!denied).then_some(SocketAddr::new(ip, endpoint.port()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyError {
    TrackerEndpoints,
    PeerEndpoints,
}

#[derive(Clone)]
pub struct EndpointPolicy {
    tracker_endpoints: Vec<SocketAddr>,
    peer_endpoints: Vec<SocketAddr>,
}

impl EndpointPolicy {
    pub fn parse(trackers: &str, peers: &str) -> Result<Self, PolicyError> {
        Ok(Self {
            tracker_endpoints: parse_endpoints(trackers).ok_or(PolicyError::TrackerEndpoints)?,
            peer_endpoints: parse_endpoints(peers).ok_or(PolicyError::PeerEndpoints)?,
        })
    }

    pub fn allows_tracker(&self, endpoint: SocketAddr) -> bool {
        authorized_address(endpoint)
            .is_some_and(|endpoint| self.tracker_endpoints.contains(&endpoint))
    }

    pub fn authorized_peers(
        &self,
        candidates: impl IntoIterator<Item = SocketAddr>,
    ) -> Vec<SocketAddr> {
        let mut peers = Vec::with_capacity(MAX_ATTEMPTED_PEERS);
        for candidate in candidates {
            let Some(endpoint) = authorized_address(candidate) else {
                continue;
            };
            if self.peer_endpoints.contains(&endpoint) && !peers.contains(&endpoint) {
                peers.push(endpoint);
                if peers.len() == MAX_ATTEMPTED_PEERS {
                    break;
                }
            }
        }
        peers
    }
}

fn parse_endpoints(value: &str) -> Option<Vec<SocketAddr>> {
    let mut endpoints = Vec::new();
    for item in value.split(',') {
        let endpoint = parse_endpoint(item.trim())?;
        if endpoints.len() == MAX_CONFIGURED_ENDPOINTS || endpoints.contains(&endpoint) {
            return None;
        }
        endpoints.push(endpoint);
    }
    Some(endpoints)
}

use super::{SetupRole, SourceFilter, SsrcAttribute};
use std::net::IpAddr;

/// Parse the remainder of an `a=ssrc` line: `<id> <name>[:<value>]`.
pub(super) fn parse_ssrc(rest: &str) -> Option<SsrcAttribute> {
    let (ssrc, rest) = rest.split_once(char::is_whitespace)?;
    let ssrc = ssrc.trim().parse::<u32>().ok()?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    let (name, value) = match rest.split_once(':') {
        Some((name, value)) => (name, Some(value.trim().to_string())),
        None => (rest, None),
    };
    Some(SsrcAttribute {
        ssrc,
        name: name.trim().to_string(),
        value,
    })
}

/// Parse an a=setup role (RFC 4145).
pub(super) fn parse_setup_role(value: &str) -> Option<SetupRole> {
    match value.trim().to_ascii_lowercase().as_str() {
        "active" => Some(SetupRole::Active),
        "passive" => Some(SetupRole::Passive),
        "actpass" => Some(SetupRole::ActPass),
        _ => None,
    }
}

/// Parse an a=source-filter value (RFC 4570):
/// <incl|excl> <nettype> <addrtype> <dest> <src>...
pub(super) fn parse_source_filter(value: &str) -> Option<SourceFilter> {
    let mut fields = value.split_whitespace();
    let mode = fields.next()?.to_ascii_lowercase();
    let include = match mode.as_str() {
        "incl" | "include" => true,
        "excl" | "exclude" => false,
        _ => return None,
    };
    let nettype = fields.next()?.to_string();
    let addrtype = fields.next()?.to_string();
    let destination = fields.next()?.parse::<IpAddr>().ok()?;
    let sources = fields
        .filter_map(|field| field.parse::<IpAddr>().ok())
        .collect();
    Some(SourceFilter {
        include,
        nettype,
        addrtype,
        destination,
        sources,
    })
}

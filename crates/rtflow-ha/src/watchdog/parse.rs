use super::*;

pub(crate) fn extract_string_field(text: &str, key: &str) -> Option<String> {
    let at = text.find(key)?;
    let tail = text.get(at..)?;
    let colon = tail.find(':')?;
    let rest = tail.get(colon..)?;
    let open = rest.find('"')?;
    let close = rest.get(open.saturating_add(1)..)?.find('"')?;
    let start = open.saturating_add(1);
    let value = rest.get(start..start.saturating_add(close))?;
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

pub(crate) fn extract_i64_field(text: &str, key: &str, fallback: i64) -> i64 {
    let Some(at) = text.find(key) else {
        return fallback;
    };
    let Some(tail) = text.get(at..) else {
        return fallback;
    };
    let Some(colon) = tail.find(':') else {
        return fallback;
    };
    let digits: String = tail
        .get(colon..)
        .map(|rest| {
            rest.chars()
                .skip(1)
                .skip_while(|ch| ch.is_whitespace())
                .take_while(|ch| ch.is_ascii_digit() || *ch == '-')
                .collect()
        })
        .unwrap_or_default();
    digits.parse::<i64>().unwrap_or(fallback)
}

pub(crate) fn extract_string_array(text: &str, field: &str) -> Vec<String> {
    let mut values = Vec::new();
    if let Some(at) = text.find(field) {
        let tail = text.get(at..).unwrap_or("");
        if let (Some(open), Some(close)) = (tail.find('['), tail.find(']'))
            && let Some(list) = tail.get(open.saturating_add(1)..close)
        {
            for part in list.split(',') {
                let trimmed = part.trim().trim_matches('"');
                if !trimmed.is_empty() {
                    values.push(trimmed.to_string());
                }
            }
        }
    }
    values
}

pub(crate) fn parse_peer_body(text: &str) -> Option<PeerStatus> {
    let at = text.find("\"active\":")?;
    let rest = text.get(at + "\"active\":".len()..)?;
    let active = if rest.starts_with("true") {
        true
    } else if rest.starts_with("false") {
        false
    } else {
        return None;
    };
    let mut mounts = Vec::new();
    if let Some(list_at) = text.find("mount_list") {
        let tail = text.get(list_at..)?;
        if let (Some(open), Some(close)) = (tail.find('['), tail.find(']')) {
            let list = tail.get(open.saturating_add(1)..close)?;
            for part in list.split(',') {
                let trimmed = part.trim().trim_matches('"');
                if !trimmed.is_empty() {
                    mounts.push(trimmed.to_string());
                }
            }
        }
    }
    Some(PeerStatus {
        active,
        mounts,
        digest: extract_string_field(text, "config_digest"),
        epoch: u64::try_from(extract_i64_field(text, "epoch", 0)).unwrap_or(0),
        node_id: extract_string_field(text, "node_id"),
        rtsp_port: u16::try_from(extract_i64_field(text, "rtsp_port", 0)).unwrap_or(0),
        sessions_active: extract_i64_field(text, "sessions_active", 0),
        version: u32::try_from(extract_i64_field(text, "version", 0)).unwrap_or(0),
        term: u64::try_from(extract_i64_field(text, "term", 0)).unwrap_or(0),
        members: extract_string_array(text, "members"),
        mounts_digest: extract_string_field(text, "mounts_digest").unwrap_or_default(),
        mounts_unchanged: text.contains("\"mounts_unchanged\":true"),
        origins: extract_string_array(text, "origins"),
        pulling: extract_string_array(text, "pulling"),
    })
}

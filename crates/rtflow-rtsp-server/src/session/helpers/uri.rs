use super::*;

pub(crate) fn track_for_uri(
    description: &MediaDescription,
    uri: &str,
) -> Result<rtflow_media::TrackDescription> {
    let requested = url::Url::parse(uri).ok();
    description
        .tracks
        .iter()
        .find(|track| {
            if let Ok(control) = url::Url::parse(&track.control) {
                return requested.as_ref() == Some(&control);
            }
            let requested_path = uri_path(uri);
            let control = track.control.trim_start_matches('/');
            requested_path == track.control.as_ref()
                || requested_path.ends_with(&format!("/{control}"))
        })
        .cloned()
        .or_else(|| {
            // Some clients (notably FFmpeg for a single-track publisher) send
            // SETUP on the aggregate URL instead of the track control URL.
            (description.tracks.len() == 1)
                .then(|| description.tracks.first().cloned())
                .flatten()
        })
        .ok_or_else(|| Error::Rtsp(format!("no track matches SETUP URI {uri}")))
}

pub(crate) async fn registered_mount_for_uri(
    state: &State,
    uri: &str,
) -> Option<(String, Arc<Mount>)> {
    let requested = uri_path(uri);
    state
        .mounts
        .find_longest_prefix(&requested)
        .map(|(path, mount)| (path.to_string(), mount))
}
pub(crate) fn uri_path(uri: &str) -> String {
    let raw = url::Url::parse(uri)
        .map(|u| u.path().to_owned())
        .unwrap_or_else(|_| uri.to_owned());
    percent_decode_path(&raw)
}

/// Decode `%XX` escapes in a URL path (filenames with spaces or non-ASCII
/// names arrive percent-encoded). `+` is a literal in paths, not a space.
fn percent_decode_path(value: &str) -> String {
    let bytes = value.as_bytes();
    if !bytes.contains(&b'%') {
        return value.to_owned();
    }
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes.get(index).copied() {
            Some(b'%') if index.saturating_add(2) < bytes.len() => {
                let hex = |byte: u8| match byte {
                    b'0'..=b'9' => Some(byte.saturating_sub(b'0')),
                    b'a'..=b'f' => Some(byte.saturating_sub(b'a').saturating_add(10)),
                    b'A'..=b'F' => Some(byte.saturating_sub(b'A').saturating_add(10)),
                    _ => None,
                };
                match (
                    hex(bytes.get(index.saturating_add(1)).copied().unwrap_or(0)),
                    hex(bytes.get(index.saturating_add(2)).copied().unwrap_or(0)),
                ) {
                    (Some(high), Some(low)) => {
                        output.push(high.wrapping_shl(4) | low);
                        index = index.saturating_add(3);
                    }
                    _ => {
                        output.push(b'%');
                        index = index.saturating_add(1);
                    }
                }
            }
            Some(byte) => {
                output.push(byte);
                index = index.saturating_add(1);
            }
            None => break,
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

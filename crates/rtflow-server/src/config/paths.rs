use super::*;

pub(super) static EMPTY_RULE: PathRule = PathRule {
    enabled: false,
    publish: false,
    read: false,
    record: false,
    hls: false,
    dash: false,
    flv: false,
    webrtc: false,
    max_readers: 0,
    tenant: None,
    labels: BTreeMap::new(),
};

pub(super) fn validate_path_pattern(pattern: &str) -> Result<(), ConfigError> {
    if pattern.trim().is_empty() {
        return Err(ConfigError::Invalid("paths: empty pattern".into()));
    }
    if pattern.starts_with('/') || pattern.contains("..") {
        return Err(ConfigError::Invalid(format!(
            "paths: invalid pattern {pattern:?}"
        )));
    }
    Ok(())
}

/// Glob match over `/`-separated path segments: `*` matches one segment,
/// `**` matches zero or more.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    fn segments_match(pattern: &[&str], path: &[&str]) -> bool {
        match pattern.split_first() {
            None => path.is_empty(),
            Some((segment, rest)) if *segment == "**" => {
                if segments_match(rest, path) {
                    return true;
                }
                if let Some((_, tail)) = path.split_first() {
                    return segments_match(pattern, tail);
                }
                false
            }
            Some((segment, rest)) => match path.split_first() {
                Some((candidate, tail)) => {
                    (segment == candidate || *segment == "*") && segments_match(rest, tail)
                }
                None => false,
            },
        }
    }
    let pattern: Vec<&str> = pattern.trim_matches('/').split('/').collect();
    let path: Vec<&str> = path.trim_matches('/').split('/').collect();
    segments_match(&pattern, &path)
}

pub(super) fn specificity(pattern: &str) -> (usize, usize) {
    let wildcards = pattern.matches('*').count();
    (pattern.len().saturating_sub(wildcards), wildcards)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct PathRule {
    pub enabled: bool,
    pub publish: bool,
    pub read: bool,
    pub record: bool,
    pub hls: bool,
    pub dash: bool,
    pub flv: bool,
    pub webrtc: bool,
    pub max_readers: usize,
    pub tenant: Option<String>,
    pub labels: BTreeMap<String, String>,
}

impl Default for PathRule {
    fn default() -> Self {
        Self {
            enabled: true,
            publish: true,
            read: true,
            record: false,
            hls: true,
            dash: true,
            flv: true,
            webrtc: true,
            max_readers: 0,
            tenant: None,
            labels: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct DiscoverySection {
    pub public: bool,
    pub token: Option<String>,
    pub compat_mediamtx: bool,
}

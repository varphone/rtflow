use super::*;

/// Expand `${NAME}` references. A missing variable is a configuration error:
/// silently substituting an empty secret would be worse than failing.
pub fn expand_env(text: &str) -> Result<String, ConfigError> {
    let mut output = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let (code, comment) = split_toml_comment(line);
        output.push_str(&expand_env_fragment(code)?);
        output.push_str(comment);
    }
    Ok(output)
}

/// Split a TOML line at the first `#` outside a quoted string. This is not a
/// full TOML parser, but it keeps `${ENV}` in comments from being expanded
/// (the common way examples document optional secrets).
fn split_toml_comment(line: &str) -> (&str, &str) {
    let mut in_basic = false;
    let mut in_literal = false;
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        match ch {
            '\\' if in_basic && !escaped => {
                escaped = true;
                continue;
            }
            '"' if !in_literal && !escaped => in_basic = !in_basic,
            '\'' if !in_basic => in_literal = !in_literal,
            '#' if !in_basic && !in_literal => return (&line[..index], &line[index..]),
            _ => {}
        }
        escaped = false;
    }
    (line, "")
}

fn expand_env_fragment(text: &str) -> Result<String, ConfigError> {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        output.push_str(&rest[..start]);
        let after = &rest[start.saturating_add(2)..];
        let Some(end) = after.find('}') else {
            return Err(ConfigError::Invalid("unterminated ${...}".into()));
        };
        let name = &after[..end];
        if name.is_empty() {
            return Err(ConfigError::Invalid("empty ${...}".into()));
        }
        let value = std::env::var(name)
            .map_err(|_| ConfigError::Invalid(format!("environment variable {name} is not set")))?;
        output.push_str(&value);
        rest = &after[end.saturating_add(1)..];
    }
    output.push_str(rest);
    Ok(output)
}

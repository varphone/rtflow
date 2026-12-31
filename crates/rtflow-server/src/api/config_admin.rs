use super::*;

impl ApiState {
    /// Path of a control-plane admin API endpoint under the configured
    /// `[http] admin_base_path` prefix (e.g. `/admin/api/v1` + suffix).
    pub(super) fn admin_path(&self, suffix: &str) -> String {
        format!("{}/api/v1{suffix}", self.config.http.admin_base_path)
    }
}

pub(super) fn json_value_type(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(number) => {
            if number.is_f64() {
                "number"
            } else {
                "integer"
            }
        }
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Self-describing configuration schema derived from `Config::default()`:
/// section/field names with JSON types and default values (durations render
/// via their humantime serde form). Generated on demand for the admin API;
/// no per-field hand-written table to drift out of sync.
/// Replace every `<redacted>` marker string with null so the form
/// view can render secret fields as empty inputs.
pub(super) fn blank_redacted_secrets(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) if text == "<redacted>" => {
            *value = serde_json::Value::Null;
        }
        serde_json::Value::Array(items) => {
            for item in items {
                blank_redacted_secrets(item);
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values_mut() {
                blank_redacted_secrets(item);
            }
        }
        _ => {}
    }
}

/// Inverse of blank_redacted_secrets for form saves: wherever the
/// redacted base carries the marker and the incoming value is
/// null, put the on-disk secret back.
pub(super) fn restore_redacted_secrets(
    incoming: &mut serde_json::Value,
    base: &serde_json::Value,
    redacted: &serde_json::Value,
) {
    if redacted.as_str() == Some("<redacted>") {
        if incoming.is_null() {
            *incoming = base.clone();
        }
        return;
    }
    match (incoming, base, redacted) {
        (
            serde_json::Value::Object(incoming_map),
            serde_json::Value::Object(base_map),
            serde_json::Value::Object(redacted_map),
        ) => {
            for (key, incoming_value) in incoming_map.iter_mut() {
                if let (Some(base_value), Some(redacted_value)) =
                    (base_map.get(key), redacted_map.get(key))
                {
                    restore_redacted_secrets(incoming_value, base_value, redacted_value);
                }
            }
        }
        (
            serde_json::Value::Array(incoming_items),
            serde_json::Value::Array(base_items),
            serde_json::Value::Array(redacted_items),
        ) => {
            for ((incoming_item, base_item), redacted_item) in incoming_items
                .iter_mut()
                .zip(base_items.iter())
                .zip(redacted_items.iter())
            {
                restore_redacted_secrets(incoming_item, base_item, redacted_item);
            }
        }
        _ => {}
    }
}

pub(super) fn config_schema_json() -> serde_json::Value {
    let default = serde_json::to_value(Config::default()).unwrap_or(serde_json::Value::Null);
    let sections: Vec<serde_json::Value> = default
        .as_object()
        .map(|sections| {
            sections
                .iter()
                .map(|(name, value)| {
                    let fields: Vec<serde_json::Value> = value
                        .as_object()
                        .map(|fields| {
                            fields
                                .iter()
                                .map(|(fname, fval)| {
                                    json!({"name": fname, "type": json_value_type(fval), "default": fval})
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    json!({"name": name, "type": json_value_type(value), "default": value, "fields": fields})
                })
                .collect()
        })
        .unwrap_or_default();
    json!({"sections": sections})
}

#[derive(Deserialize)]
pub(super) struct ConfigWriteBody {
    pub(super) toml: String,
}

/// Write `toml` to `path` atomically (temp file in the same directory +
/// rename) so a crash mid-write cannot truncate the live config.
pub(super) fn write_config_atomic(path: &std::path::Path, toml: &str) -> Result<(), (u16, String)> {
    let tmp = path.with_extension(format!("toml.tmp-{}", std::process::id()));
    let write_result = (|| -> std::io::Result<()> {
        std::fs::write(&tmp, toml)?;
        std::fs::rename(&tmp, path)
    })();
    write_result.map_err(|error| {
        let _ = std::fs::remove_file(&tmp);
        (
            500,
            format!("failed to write config {}: {error}", path.display()),
        )
    })
}

/// Ask our own process to reload via SIGHUP (the same path an operator
/// would trigger externally). Returns false on non-unix platforms.
pub(super) fn signal_self_reload() -> bool {
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .arg("-HUP")
            .arg(std::process::id().to_string())
            .status()
            .is_ok_and(|status| status.success())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[cfg(test)]
mod config_json_tests {
    use super::{blank_redacted_secrets, restore_redacted_secrets};
    use serde_json::json;

    #[test]
    fn blank_and_restore_secrets_round_trip() {
        let base = json!({
            "a": {"password": "s3cret"},
            "list": [{"token": "t1"}, {"token": "t2"}],
            "keep_null": null,
        });
        let redacted = json!({
            "a": {"password": "<redacted>"},
            "list": [{"token": "<redacted>"}, {"token": "<redacted>"}],
            "keep_null": null,
        });
        let mut incoming = json!({
            "a": {"password": null},
            "list": [{"token": null}, {"token": "new"}],
            "keep_null": null,
        });
        restore_redacted_secrets(&mut incoming, &base, &redacted);
        assert_eq!(
            incoming,
            json!({
                "a": {"password": "s3cret"},
                "list": [{"token": "t1"}, {"token": "new"}],
                "keep_null": null,
            })
        );
        let mut marked = redacted;
        blank_redacted_secrets(&mut marked);
        assert_eq!(marked["a"]["password"], serde_json::Value::Null);
        assert_eq!(marked["list"][1]["token"], serde_json::Value::Null);
    }
}

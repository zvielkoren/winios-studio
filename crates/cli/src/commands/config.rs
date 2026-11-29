//! `winios config show|path|get|set|reset`.
//!
//! Keys are dotted camelCase paths into the serialized [`AppConfig`]
//! (`vm.ramGb`, `signing.mode`, `telemetry.defaultThresholdDb`). Values are
//! patched on a `serde_json::Value` and the result is re-deserialized, so the
//! type system of `AppConfig` is the validator.

use anyhow::{bail, Context};
use serde_json::{Map, Value};
use winios_core::AppConfig;

use super::print_json;
use crate::app::AppContext;
use crate::cli::{ConfigArgs, ConfigCommand};
use crate::EXIT_OK;

/// `winios config ...`.
pub async fn run(ctx: &AppContext, args: &ConfigArgs) -> anyhow::Result<u8> {
    match &args.action {
        ConfigCommand::Show { json } => {
            let cfg = ctx.config.get();
            if *json {
                print_json(ctx, &cfg)?;
            } else {
                let text =
                    toml::to_string_pretty(&cfg).context("could not render the config as TOML")?;
                ctx.ui.println(text.trim_end());
            }
        }
        ConfigCommand::Path => ctx.ui.println(ctx.config.path().display().to_string()),
        ConfigCommand::Get { key } => {
            let value = get_value(&ctx.config.get(), key)?;
            ctx.ui.println(match &value {
                Value::String(s) => s.clone(),
                other => serde_json::to_string_pretty(other)?,
            });
        }
        ConfigCommand::Set { key, value } => {
            let current = ctx.config.get();
            let (updated, canonical) = patch_config(&current, key, value)?;
            persist(ctx, updated).await?;
            let shown = get_value(&ctx.config.get(), &canonical)?;
            ctx.ui
                .success(format!("{canonical} = {}", serde_json::to_string(&shown)?));
        }
        ConfigCommand::Reset => {
            persist(ctx, AppConfig::default()).await?;
            ctx.ui.success(format!(
                "Configuration reset to defaults ({})",
                ctx.config.path().display()
            ));
        }
    }
    Ok(EXIT_OK)
}

async fn persist(ctx: &AppContext, cfg: AppConfig) -> anyhow::Result<()> {
    let manager = ctx.config.clone();
    let path = manager.path().to_path_buf();
    tokio::task::spawn_blocking(move || manager.set(cfg))
        .await
        .context("config writer task failed")?
        .with_context(|| format!("could not save {}", path.display()))
}

fn normalize(key: &str) -> String {
    key.chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

/// Find `segment` in `map` exactly, or by case/underscore-insensitive match.
fn resolve_segment(map: &Map<String, Value>, segment: &str) -> Option<String> {
    if map.contains_key(segment) {
        return Some(segment.to_string());
    }
    let want = normalize(segment);
    map.keys().find(|k| normalize(k) == want).cloned()
}

fn split_key(key: &str) -> anyhow::Result<Vec<&str>> {
    let parts: Vec<&str> = key.split('.').map(str::trim).collect();
    if key.trim().is_empty() || parts.iter().any(|p| p.is_empty()) {
        bail!("invalid key `{key}` (expected e.g. `vm.ramGb`)");
    }
    Ok(parts)
}

/// Resolve a dotted key to its canonical camelCase spelling (e.g. `vm.ram_gb` → `vm.ramGb`).
pub fn canonical_key(root: &Value, key: &str) -> anyhow::Result<String> {
    let mut node = root;
    let mut canonical = Vec::new();
    for seg in split_key(key)? {
        let Value::Object(map) = node else {
            bail!("`{}` is not a section", canonical.join("."));
        };
        let Some(found) = resolve_segment(map, seg) else {
            let mut valid: Vec<&String> = map.keys().collect();
            valid.sort();
            let prefix = if canonical.is_empty() {
                String::new()
            } else {
                format!("{}.", canonical.join("."))
            };
            let valid = valid
                .iter()
                .map(|k| format!("{prefix}{k}"))
                .collect::<Vec<_>>()
                .join(", ");
            bail!("unknown config key `{key}`; valid keys here: {valid}");
        };
        node = &map[&found];
        canonical.push(found);
    }
    Ok(canonical.join("."))
}

/// Read the value at `key`.
pub fn get_value(cfg: &AppConfig, key: &str) -> anyhow::Result<Value> {
    let root = serde_json::to_value(cfg)?;
    let canonical = canonical_key(&root, key)?;
    let mut node = &root;
    for seg in canonical.split('.') {
        node = &node[seg];
    }
    Ok(node.clone())
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// Candidate JSON values for `raw`, most specific first, given the current value's type.
pub fn candidates(existing: &Value, raw: &str) -> Vec<Value> {
    let trimmed = raw.trim();
    let mut out = Vec::new();
    if matches!(trimmed.to_ascii_lowercase().as_str(), "null" | "none") {
        out.push(Value::Null);
    }
    match existing {
        Value::Bool(_) => out.extend(parse_bool(trimmed).map(Value::Bool)),
        Value::Number(n) => {
            if n.is_u64() {
                out.extend(trimmed.parse::<u64>().ok().map(Value::from));
            }
            if n.is_i64() || n.is_u64() {
                out.extend(trimmed.parse::<i64>().ok().map(Value::from));
            }
            out.extend(
                trimmed
                    .parse::<f64>()
                    .ok()
                    .filter(|f| f.is_finite())
                    .and_then(serde_json::Number::from_f64)
                    .map(Value::Number),
            );
        }
        Value::Array(_) => {
            if trimmed.starts_with('[') {
                out.extend(serde_json::from_str::<Value>(trimmed).ok());
            } else if trimmed.is_empty() {
                out.push(Value::Array(Vec::new()));
            } else {
                out.push(Value::Array(
                    trimmed
                        .split(',')
                        .map(|s| Value::String(s.trim().to_string()))
                        .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                        .collect(),
                ));
            }
        }
        Value::String(_) => {}
        Value::Null => {
            // Unknown type (an unset optional): try JSON scalars, then a string.
            if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                if !v.is_null() && !v.is_object() {
                    out.push(v);
                }
            }
        }
        Value::Object(_) => {}
    }
    out.push(Value::String(raw.to_string()));
    out
}

fn values_equivalent(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(x), Some(y)) => (x - y).abs() <= 1e-6 * x.abs().max(y.abs()).max(1.0),
            _ => x == y,
        },
        _ => a == b,
    }
}

/// Apply `key = raw` to `cfg`, returning the validated config and the canonical key.
pub fn patch_config(cfg: &AppConfig, key: &str, raw: &str) -> anyhow::Result<(AppConfig, String)> {
    let root = serde_json::to_value(cfg)?;
    let canonical = canonical_key(&root, key)?;
    let segments: Vec<&str> = canonical.split('.').collect();
    let mut existing = &root;
    for seg in &segments {
        existing = &existing[*seg];
    }
    if let Value::Object(map) = existing {
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        let keys = keys
            .iter()
            .map(|k| format!("{canonical}.{k}"))
            .collect::<Vec<_>>()
            .join(", ");
        bail!("`{canonical}` is a section; set one of: {keys}");
    }

    let mut last_err = None;
    for candidate in candidates(existing, raw) {
        let mut patched = root.clone();
        let mut node = &mut patched;
        for seg in &segments {
            node = &mut node[*seg];
        }
        *node = candidate.clone();
        match serde_json::from_value::<AppConfig>(patched) {
            Ok(new_cfg) => {
                // Make sure the value survived the round-trip (not silently defaulted).
                let check = serde_json::to_value(&new_cfg)?;
                let mut got = &check;
                for seg in &segments {
                    got = &got[*seg];
                }
                if values_equivalent(got, &candidate) {
                    // Reject values that make the edited key invalid (range, format, ...).
                    if let Some(issue) = new_cfg
                        .validate()
                        .into_iter()
                        .find(|i| i.is_error() && i.field == canonical)
                    {
                        bail!("invalid value `{raw}` for `{canonical}`: {}", issue.message);
                    }
                    return Ok((new_cfg, canonical));
                }
                last_err = Some(format!("value was not accepted (became {got})"));
            }
            Err(e) => last_err = Some(e.to_string()),
        }
    }
    bail!(
        "invalid value `{raw}` for `{canonical}` (currently {existing}): {}",
        last_err.unwrap_or_else(|| "unsupported value".into())
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use winios_core::SigningMode;

    #[test]
    fn rejects_values_that_fail_validation() {
        let cfg = AppConfig::default();
        let err = patch_config(&cfg, "vm.ramGb", "0").unwrap_err();
        assert!(err.to_string().contains("vm.ramGb"), "{err}");
    }

    #[test]
    fn sets_numbers_bools_and_strings() {
        let cfg = AppConfig::default();
        let (c, k) = patch_config(&cfg, "vm.ramGb", "12").unwrap();
        assert_eq!(k, "vm.ramGb");
        assert_eq!(c.vm.ram_gb, 12);
        let (c, _) = patch_config(&c, "usb.autoAttach", "off").unwrap();
        assert!(!c.usb.auto_attach);
        let (c, _) = patch_config(&c, "vm.sshHost", "10.0.0.2").unwrap();
        assert_eq!(c.vm.ssh_host, "10.0.0.2");
        let (c, _) = patch_config(&c, "telemetry.defaultThresholdDb", "-25.3").unwrap();
        assert!((c.telemetry.default_threshold_db + 25.3).abs() < 1e-4);
        assert_eq!(c.vm.ram_gb, 12, "earlier edits preserved");
    }

    #[test]
    fn accepts_snake_case_and_case_insensitive_keys() {
        let (c, k) = patch_config(&AppConfig::default(), "VM.ram_gb", "16").unwrap();
        assert_eq!(k, "vm.ramGb");
        assert_eq!(c.vm.ram_gb, 16);
    }

    #[test]
    fn sets_enums_options_and_lists() {
        let cfg = AppConfig::default();
        let (c, _) = patch_config(&cfg, "signing.mode", "sideloader").unwrap();
        assert_eq!(c.signing.mode, SigningMode::Sideloader);
        assert!(patch_config(&cfg, "signing.mode", "bogus").is_err());

        let (c, _) = patch_config(&cfg, "build.projectDir", "C:\\src\\my app").unwrap();
        assert_eq!(
            c.build.project_dir,
            Some(std::path::PathBuf::from("C:\\src\\my app"))
        );
        let (c, _) = patch_config(&c, "build.projectDir", "null").unwrap();
        assert_eq!(c.build.project_dir, None);

        // Option<String> that looks numeric stays a string.
        let (c, _) = patch_config(&cfg, "signing.teamId", "1234567890").unwrap();
        assert_eq!(c.signing.team_id.as_deref(), Some("1234567890"));

        assert!(patch_config(&cfg, "signing.teamId", "12345").is_err());
        let (c, _) = patch_config(&cfg, "build.extraArgs", "--verbose, --no-pub").unwrap();
        assert_eq!(c.build.extra_args, vec!["--verbose", "--no-pub"]);
        let (c, _) = patch_config(&c, "build.extraArgs", r#"["-a"]"#).unwrap();
        assert_eq!(c.build.extra_args, vec!["-a"]);
        let (c, _) = patch_config(&c, "build.extraArgs", "").unwrap();
        assert!(c.build.extra_args.is_empty());
    }

    #[test]
    fn rejects_bad_keys_and_values() {
        let cfg = AppConfig::default();
        let err = patch_config(&cfg, "vm.ramGigs", "4")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("unknown config key") && err.contains("vm.ramGb"),
            "{err}"
        );
        let err = patch_config(&cfg, "vm", "4").unwrap_err().to_string();
        assert!(err.contains("is a section"), "{err}");
        assert!(patch_config(&cfg, "vm.ramGb", "lots").is_err());
        assert!(patch_config(&cfg, "vm.ramGb", "-1").is_err());
        assert!(patch_config(&cfg, "vm.sshPort", "70000").is_err());
        assert!(patch_config(&cfg, "vm.ramGb", "null").is_err());
        assert!(patch_config(&cfg, "", "1").is_err());
        assert!(patch_config(&cfg, "vm..ramGb", "1").is_err());
        assert!(patch_config(&cfg, "vm.ramGb.x", "1").is_err());
    }

    #[test]
    fn reads_values() {
        let cfg = AppConfig::default();
        assert_eq!(
            get_value(&cfg, "vm.ramGb").unwrap(),
            Value::from(cfg.vm.ram_gb)
        );
        assert!(get_value(&cfg, "vm").unwrap().is_object());
        assert!(get_value(&cfg, "nope").is_err());
    }
}

//! Which provider and model runs a task. See `tidetable/agents.py`.
//!
//! Configuration is layered, last wins: built-in, user, repo, the todo file, then the task
//! itself. Each configured layer contributes twice, first the preset its `provider` names,
//! then its own per-tier settings.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::events::env_get;
use crate::json::read_json;
use crate::{Error, Result, Task, Todo};

mod command;
pub use command::Agents;

const DEFAULT_PROVIDER: &str = "anthropic";
const CONFIG_FILENAME: &str = "agents.json";

/// Cheapest first; a `complexity_range` expands along this list.
const COMPLEXITIES: [&str; 4] = ["low", "medium", "high", "very high"];
/// The tier for each of [`COMPLEXITIES`], cheapest first.
const TIERS: [&str; 4] = [
    "basic_dev_agent",
    "mid_dev_agent",
    "pro_dev_agent",
    "flagship",
];
const FALLBACK_TIER: &str = "mid_dev_agent";

/// The provider's model for each of [`TIERS`]. The same data as `PROVIDER_PRESETS` in
/// `tidetable/agents.py`; `tests/parity.rs` fails when they differ.
fn preset_models(provider: &str) -> Option<[&'static str; 4]> {
    match provider {
        "anthropic" => Some([
            "claude-haiku-4-5",
            "claude-sonnet-5",
            "claude-opus-5",
            "claude-fable-5-1",
        ]),
        "opencode-go" => Some([
            "glm-5.3-flash",
            "glm-5.3-flash",
            "deepseek-v4-pro",
            "qwen3.8-max",
        ]),
        _ => None,
    }
}

/// Every tier's settings with the layers merged.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tiers {
    settings: Map<String, Value>,
    sources: Map<String, Value>,
    provider: String,
    provider_source: &'static str,
}

impl Tiers {
    /// Resolve for a todo file, reading the user's config and the one in its repository.
    pub fn resolve(todo: &Todo, todo_path: impl AsRef<Path>) -> Result<Tiers> {
        Self::load(Some(todo), todo_path.as_ref())
    }

    fn load(todo: Option<&Todo>, start: &Path) -> Result<Tiers> {
        let user = read_config(&user_config_path())?;
        let repo = match find_repo_config(start) {
            Some(path) => read_config(&path)?,
            None => Map::new(),
        };
        let own = todo
            .and_then(|t| t.data().get("agent_config"))
            .and_then(Value::as_object);

        let mut tiers = Tiers::default();
        tiers.add_preset(DEFAULT_PROVIDER, "built-in");
        for (label, config) in [("user", Some(&user)), ("repo", Some(&repo)), ("todo", own)] {
            let Some(config) = config else { continue };
            if let Some(provider) = config
                .get("provider")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
            {
                tiers.add_preset(provider, label);
            }
            if let Some(layer) = config.get("tiers").and_then(Value::as_object) {
                tiers.add(layer, label);
            }
        }
        Ok(tiers)
    }

    pub fn data(&self) -> &Map<String, Value> {
        &self.settings
    }

    pub fn sources(&self) -> &Map<String, Value> {
        &self.sources
    }

    fn add_preset(&mut self, provider: &str, label: &'static str) {
        self.provider = provider.into();
        self.provider_source = label;
        let source = if label == "built-in" {
            label.into()
        } else {
            format!("{label} preset")
        };
        self.add(&preset(provider), &source);
    }

    fn add(&mut self, layer: &Map<String, Value>, label: &str) {
        for (tier, config) in layer {
            let Value::Object(config) = config else {
                continue;
            };
            let origin = self.sources.entry(tier).or_insert_with(|| json!({}));
            for key in config.keys() {
                origin[key] = label.into();
            }
            let merged = self.settings.entry(tier).or_insert_with(|| json!({}));
            if let Value::Object(merged) = merged {
                merged.extend(config.clone());
            }
        }
    }

    /// The tier that runs a task: its own `agent`, else derived from its complexity.
    fn tier_of(&self, task: Task) -> (String, bool) {
        let field = |key| task.data().get(key).and_then(Value::as_str).unwrap_or("");
        let named = field("agent");
        if !named.is_empty() {
            return (named.to_string(), false);
        }
        (self.tier_for_complexity(field("complexity")).into(), true)
    }

    pub(crate) fn tier_for_complexity(&self, complexity: &str) -> &str {
        let complexity = complexity.trim().to_lowercase();
        let mut tier = COMPLEXITIES
            .iter()
            .position(|c| *c == complexity)
            .map_or(FALLBACK_TIER, |i| TIERS[i]);
        // A tier's own range wins over the default, and a later tier over an earlier one.
        for (name, config) in &self.settings {
            let range = config.get("complexity_range").and_then(Value::as_str);
            if range.is_some_and(|r| parse_complexity_range(r).contains(&complexity.as_str())) {
                tier = name;
            }
        }
        tier
    }

    /// The settings to run one task with: its tier's, overridden by what the task sets itself,
    /// plus the tier as `agent` and whether it was derived.
    pub fn resolve_task(&self, task: Task) -> Map<String, Value> {
        let (tier, derived) = self.tier_of(task);
        let settings = self.settings.get(&tier).and_then(Value::as_object);
        let mut resolved = settings.cloned().unwrap_or_default();
        for key in ["complexity_range", "duration_minutes"] {
            resolved.shift_remove(key);
        }
        for key in ["provider", "model"] {
            resolved.entry(key).or_insert(Value::Null);
        }
        for (key, value) in resolved.iter_mut() {
            if let Some(own) = task.data().get(key).filter(|v| !v.is_null()) {
                *value = own.clone();
            }
        }
        resolved.insert("agent".into(), tier.into());
        resolved.insert("agent_derived".into(), derived.into());
        resolved.retain(|_, v| !v.is_null());
        resolved
    }
}

fn preset(provider: &str) -> Map<String, Value> {
    TIERS
        .into_iter()
        .zip(preset_models(provider).into_iter().flatten())
        .map(|(tier, model)| (tier.into(), json!({"provider":provider,"model":model})))
        .collect()
}

/// The complexities a `complexity_range` covers. Takes what people write: "High",
/// "Low-Medium", "Medium to High", "Low, Very High", "low/medium".
fn parse_complexity_range(spec: &str) -> Vec<&'static str> {
    let text = spec
        .to_lowercase()
        .replace(['–', '—'], "-")
        .replace(" to ", "-");
    let mut found = [false; COMPLEXITIES.len()];
    for segment in text.split([',', ';', '/']) {
        let mut picked = Vec::new();
        let mut rest = segment;
        while let Some(next) = rest.chars().next() {
            // From the back, so that "very high" is not read as "high".
            match COMPLEXITIES.iter().rposition(|c| rest.starts_with(c)) {
                Some(i) => {
                    picked.push(i);
                    rest = &rest[COMPLEXITIES[i].len()..];
                }
                None => rest = &rest[next.len_utf8()..],
            }
        }
        match picked[..] {
            [a, b] if segment.contains('-') => found[a.min(b)..=a.max(b)].fill(true),
            _ => picked.iter().for_each(|i| found[*i] = true),
        }
    }
    let names = COMPLEXITIES.into_iter().zip(found);
    names
        .filter(|(_, hit)| *hit)
        .map(|(name, _)| name)
        .collect()
}

/// The per-machine config file. `$TIDETABLE_CONFIG_HOME` overrides everything.
fn user_config_path() -> PathBuf {
    if let Some(home) = env_get("CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Path::new(&home).join(CONFIG_FILENAME);
    }
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    let base = var("APPDATA")
        .filter(|_| cfg!(windows))
        .or_else(|| var("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = var(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
            PathBuf::from(home.unwrap_or_default()).join(".config")
        });
    let current = base.join("tidetable").join(CONFIG_FILENAME);
    let legacy = base.join("taskerkeeper").join(CONFIG_FILENAME);
    // A pre-rename config keeps applying until the new file exists.
    if legacy.is_file() && !current.is_file() {
        legacy
    } else {
        current
    }
}

/// The `.tidetable/agents.json` (or the legacy name) in the todo file's directory or above.
fn find_repo_config(todo_path: &Path) -> Option<PathBuf> {
    let path = todo_path
        .canonicalize()
        .or_else(|_| std::path::absolute(todo_path))
        .ok()?;
    let start = if path.is_dir() { &path } else { path.parent()? };
    start
        .ancestors()
        .flat_map(|dir| [".tidetable", ".taskerkeeper"].map(|d| dir.join(d).join(CONFIG_FILENAME)))
        .find(|candidate| candidate.is_file())
}

fn read_config(path: &Path) -> Result<Map<String, Value>> {
    use io::ErrorKind::{NotADirectory, NotFound};
    match read_json(path) {
        Ok(Value::Object(config)) => Ok(config),
        Ok(_) => Ok(Map::new()),
        Err(Error::Io { source, .. }) if matches!(source.kind(), NotFound | NotADirectory) => {
            Ok(Map::new())
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::parse_complexity_range;

    #[test]
    fn complexity_ranges_as_people_write_them() {
        for (spec, want) in [
            ("High", &["high"][..]),
            ("Low-Medium", &["low", "medium"]),
            ("Medium to Very High", &["medium", "high", "very high"]),
            ("high – low", &["low", "medium", "high"]),
            ("Low, Very High", &["low", "very high"]),
            ("low/medium", &["low", "medium"]),
            ("whatever", &[]),
        ] {
            assert_eq!(parse_complexity_range(spec), want, "{spec}");
        }
    }
}

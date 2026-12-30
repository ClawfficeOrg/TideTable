//! Argument contract for the agents subcommand. Only --todo supplies a roadmap.
use super::{find_repo_config, preset, user_config_path, Tiers, CONFIG_FILENAME};
use crate::{
    json::{read_json, write_json},
    Error, FileLock, Result, TextOutput, Todo,
};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

const PROVIDERS: [&str; 2] = ["anthropic", "opencode-go"];

#[derive(Parser, Debug)]
#[command(name = "agents")]
pub struct Agents {
    #[arg(long, global = true)]
    todo: Option<PathBuf>,
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    Show {
        #[arg(long)]
        json: bool,
    },
    Providers {
        #[arg(long)]
        json: bool,
    },
    Use {
        provider: Option<String>,
        #[arg(long)]
        clear: bool,
        #[command(flatten)]
        target: Target,
    },
    Set {
        tier: String,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        option: Vec<String>,
        #[command(flatten)]
        target: Target,
    },
    Unset {
        tier: String,
        #[arg(long)]
        key: Vec<String>,
        #[command(flatten)]
        target: Target,
    },
    Path {
        #[command(flatten)]
        target: Target,
    },
}

#[derive(Debug, clap::Args)]
struct Target {
    #[arg(long, value_enum, default_value = "user")]
    scope: Scope,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq)]
enum Scope {
    User,
    Repo,
    Todo,
}

fn repo_path(start: &Path) -> Result<PathBuf> {
    let path = start.canonicalize().map_err(Error::io(start))?;
    let dir = if path.is_dir() {
        path.as_path()
    } else {
        path.parent().unwrap_or(&path)
    };
    let root = dir
        .ancestors()
        .find(|p| p.join(".git").exists())
        .unwrap_or(dir);
    let path =
        find_repo_config(start).unwrap_or_else(|| root.join(".tidetable").join(CONFIG_FILENAME));
    Ok(crate::sys::display_path(&path))
}

fn models(provider: &str, indent: &str) -> String {
    let mut rows: Vec<_> = preset(provider)
        .into_iter()
        .map(|(tier, c)| format!("{indent}{tier:<18} {}", c["model"].as_str().unwrap()))
        .collect();
    rows.sort();
    rows.join("\n")
}

impl Agents {
    pub fn run(&self) -> Result<TextOutput> {
        let start = self.todo.as_deref().unwrap_or(Path::new("."));
        let todo = self.todo.as_ref().map(Todo::load).transpose()?;
        let target = match &self.action {
            Action::Show { json } | Action::Providers { json } => {
                let tiers = Tiers::load(todo.as_ref(), start)?;
                if matches!(self.action, Action::Providers { .. }) {
                    return Ok(tiers.providers(*json));
                }
                return tiers.show(todo.as_ref(), self.todo.as_deref(), *json);
            }
            Action::Path { target }
            | Action::Use { target, .. }
            | Action::Set { target, .. }
            | Action::Unset { target, .. } => target,
        };
        let path = match target.scope {
            Scope::User => user_config_path(),
            Scope::Repo => repo_path(start)?,
            Scope::Todo => match &self.todo {
                Some(p) => crate::lock::tidy(p),
                None => {
                    return Ok(TextOutput::failure(
                        "Error: the todo scope needs a todo file".into(),
                    ))
                }
            },
        };
        if matches!(self.action, Action::Path { .. }) {
            return Ok(TextOutput::success(path.display().to_string()));
        }
        let scope = target.scope.to_possible_value().unwrap();
        let scope = scope.get_name();
        let fail = |s| Ok(TextOutput::failure(s));
        let (edit, message) = match &self.action {
            Action::Use { clear: true, .. } => (
                Edit::Clear,
                format!("✓ Cleared the provider preset from the {scope} scope"),
            ),
            Action::Use { provider, .. } => {
                let Some(p) = provider else {
                    return fail(
                        "Error: name a provider, or pass --clear to drop the current one".into(),
                    );
                };
                if !PROVIDERS.contains(&p.as_str()) {
                    return fail(format!(
                        "Error: no preset named '{p}'. Known presets: {}\n\
                         Set individual tiers instead: tidetable agents set <tier> --provider ... --model ...",
                        PROVIDERS.join(", ")
                    ));
                }
                let rows = models(p, "    ");
                (
                    Edit::Use(p),
                    format!("✓ {scope} scope now uses the {p} preset\n{rows}"),
                )
            }
            Action::Set {
                tier,
                provider,
                model,
                option,
                ..
            } => {
                let mut settings = Map::new();
                for (name, value) in [("provider", provider), ("model", model)] {
                    if let Some(v) = value.as_ref().filter(|v| !v.is_empty()) {
                        settings.insert(name.into(), json!(v));
                    }
                }
                for pair in option {
                    let Some((k, v)) = pair.split_once('=') else {
                        return fail(format!("Error: --option expects key=value, got '{pair}'"));
                    };
                    settings.insert(k.into(), json!(v));
                }
                if settings.is_empty() {
                    return fail(
                        "Error: nothing to set. Pass --provider, --model, or --option key=value"
                            .into(),
                    );
                }
                let pairs = settings
                    .iter()
                    .map(|(k, v)| format!("{k}={}", v.as_str().unwrap()))
                    .collect::<Vec<_>>()
                    .join(", ");
                (
                    Edit::Set(tier, settings),
                    format!("✓ {tier}: {pairs} ({scope} scope)"),
                )
            }
            Action::Unset { tier, key, .. } => {
                let name = if key.is_empty() {
                    tier.clone()
                } else {
                    format!("{tier} {}", key.join(", "))
                };
                (
                    Edit::Unset(tier, key),
                    format!("✓ Removed {name} from the {scope} scope"),
                )
            }
            _ => unreachable!(),
        };
        if !edit.apply(&path, target.scope)? {
            return fail(match edit {
                Edit::Unset(tier, _) => {
                    format!("Nothing to remove: {tier} is not set in the {scope} scope")
                }
                _ => format!("Nothing to clear: the {scope} scope names no provider"),
            });
        }
        Ok(TextOutput::success(format!(
            "{message}\n  {}",
            path.display()
        )))
    }
}

enum Edit<'a> {
    Use(&'a str),
    Clear,
    Set(&'a str, Map<String, Value>),
    Unset(&'a str, &'a [String]),
}

impl Edit<'_> {
    fn apply(&self, path: &Path, scope: Scope) -> Result<bool> {
        let _lock = FileLock::acquire(path)?;
        let mut data = match read_json(path) {
            Ok(Value::Object(data)) => data,
            Ok(_) => return Err(Error::NotAnObject { path: path.into() }),
            Err(Error::Io { source, .. })
                if scope != Scope::Todo && source.kind() == std::io::ErrorKind::NotFound =>
            {
                Map::new()
            }
            Err(e) => return Err(e),
        };
        let config = if scope == Scope::Todo {
            object(&mut data, "agent_config", path)?
        } else {
            object(&mut data, "tiers", path)?;
            data.entry("version").or_insert(json!(1));
            &mut data
        };
        match self {
            Self::Use(p) => {
                config.insert("provider".into(), json!(p));
            }
            Self::Clear => {
                if config.shift_remove("provider").is_none() {
                    return Ok(false);
                }
            }
            Self::Set(tier, settings) => {
                object(object(config, "tiers", path)?, tier, path)?.extend(settings.clone())
            }
            Self::Unset(tier, keys) => {
                let tiers = object(config, "tiers", path)?;
                if !tiers.contains_key(*tier) {
                    return Ok(false);
                }
                let settings = object(tiers, tier, path)?;
                for k in *keys {
                    settings.shift_remove(k);
                }
                if keys.is_empty() || settings.is_empty() {
                    tiers.shift_remove(*tier);
                }
            }
        }
        write_json(&data, path)?;
        Ok(true)
    }
}

fn object<'a>(
    data: &'a mut Map<String, Value>,
    key: &str,
    path: &Path,
) -> Result<&'a mut Map<String, Value>> {
    data.entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| {
            Error::io(path)(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{key} must be an object"),
            ))
        })
}

impl Tiers {
    fn providers(&self, machine: bool) -> TextOutput {
        if machine {
            let presets: Map<_, _> = PROVIDERS
                .into_iter()
                .map(|p| (p.into(), Value::Object(preset(p))))
                .collect();
            return TextOutput::success(
                json!({"active":self.provider,"presets":presets}).to_string(),
            );
        }
        let mut lines = vec!["Provider presets".into(), "═".repeat(62)];
        for p in PROVIDERS {
            let marker = if self.provider == p { "  (active)" } else { "" };
            lines.push(format!("\n{p}{marker}\n{}", models(p, "  ")));
        }
        lines.push("\nSwitch with: tidetable agents use <provider>".into());
        TextOutput::success(lines.join("\n"))
    }

    fn show(&self, todo: Option<&Todo>, path: Option<&Path>, machine: bool) -> Result<TextOutput> {
        let overrides: Vec<_> = todo
            .into_iter()
            .flat_map(Todo::tasks)
            .map(|(_, t)| t)
            .filter(|t| {
                ["provider", "model"].iter().any(|k| {
                    t.data()
                        .get(*k)
                        .and_then(Value::as_str)
                        .is_some_and(|v| !v.is_empty())
                })
            })
            .collect();
        if machine {
            let mut tiers = self.settings.clone();
            for (name, config) in &mut tiers {
                config["_sources"] = self.sources[name].clone();
            }
            let overrides: Vec<_> = overrides
                .iter()
                .map(|t| {
                    let mut row = json!({"id":t.id()});
                    for key in ["provider", "model"] {
                        if let Some(v) = t.data().get(key) {
                            row[key] = v.clone();
                        }
                    }
                    row
                })
                .collect();
            let payload = json!({
                "provider": self.provider,
                "provider_source": self.provider_source,
                "tiers": tiers,
                "overrides": overrides
            });
            return Ok(TextOutput::success(payload.to_string()));
        }
        let mut lines = vec![
            format!(
                "Provider preset: {} (from {})\n\nAgent tiers",
                self.provider, self.provider_source
            ),
            "═".repeat(62),
            format!("  {:<18} {:<12} {:<22} source", "tier", "provider", "model"),
        ];
        let mut names: Vec<_> = self.settings.keys().collect();
        names.sort();
        for name in names {
            let c = &self.settings[name];
            let origin = &self.sources[name];
            lines.push(format!(
                "  {name:<18} {:<12} {:<22} {}",
                c["provider"].as_str().unwrap_or("-"),
                c["model"].as_str().unwrap_or("-"),
                origin["model"].as_str().unwrap_or("-")
            ));
            let mut extras: Vec<_> = c
                .as_object()
                .unwrap()
                .iter()
                .filter(|(k, _)| !matches!(k.as_str(), "provider" | "model"))
                .collect();
            extras.sort_by_key(|(k, _)| *k);
            for (k, v) in extras {
                let value = v.as_str().map_or_else(|| v.to_string(), String::from);
                lines.push(format!(
                    "      {k} = {value} ({})",
                    origin[k].as_str().unwrap()
                ));
            }
        }
        if !overrides.is_empty() {
            lines.push("\nPer-task overrides:".into());
        }
        for t in overrides {
            let r = Value::Object(self.resolve_task(t));
            lines.push(format!(
                "  {} → {} / {}",
                t.id().unwrap_or("?"),
                r["provider"].as_str().unwrap_or("?"),
                r["model"].as_str().unwrap_or("?")
            ));
        }
        lines.push(format!(
            "\nConfig files (last wins):\n  user  {}\n  repo  {}",
            user_config_path().display(),
            repo_path(path.unwrap_or(Path::new(".")))?.display()
        ));
        if let Some(p) = path {
            lines.push(format!("  todo  {}", p.display()));
        }
        Ok(TextOutput::success(lines.join("\n")))
    }
}
